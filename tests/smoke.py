#!/usr/bin/env python3
"""Exercise the bridge over its real HTTP and stdio transports."""
import concurrent.futures
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ACCEPT = "application/json, text/event-stream"


def request(port, path, body=None, headers=None):
    headers = {"Accept": ACCEPT, **(headers or {})}
    data = None if body is None else json.dumps(body).encode()
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data, headers)
    try:
        response = urllib.request.urlopen(req, timeout=20)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        return response.status, response.read().decode()


def ports(count):
    sockets = [socket.socket() for _ in range(count)]
    try:
        for listener in sockets:
            listener.bind(("127.0.0.1", 0))
        return [listener.getsockname()[1] for listener in sockets]
    finally:
        for listener in sockets:
            listener.close()


def rpc(method, params=None, request_id=1):
    message = {"jsonrpc": "2.0", "method": method}
    if request_id is not None:
        message["id"] = request_id
    if params is not None:
        message["params"] = params
    return message


def start_mcp(send):
    reply = send(
        rpc("initialize", {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "p2mcp-smoke", "version": "1"},
        })
    )
    assert "tools" in reply["result"]["capabilities"], reply
    send(rpc("notifications/initialized", request_id=None))
    tools = send(rpc("tools/list"))["result"]["tools"]
    assert {tool["name"] for tool in tools} == {"list_models", "list_sessions", "receive", "respond"}


def wait_for(check, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if value := check():
                return value
        except (ConnectionError, urllib.error.URLError):
            pass
        time.sleep(0.05)
    raise AssertionError("timed out waiting for the bridge")


def smoke(binary, real_harnesses):
    mcp_port, chat_port = ports(2)
    codex_port = cc_port = mcp_port
    with tempfile.TemporaryDirectory(prefix="p2mcp-smoke-") as directory:
        config = Path(directory) / "p2mcp.toml"
        config.write_text(f"""
response_timeout_secs = 3
codex_model = "GPT-6.2-Astra-Pro"
[mcp]
port = {mcp_port}
token_env = "P2MCP_SMOKE_TOKEN"
[[models]]
id = "GPT-6.2-Astra-Pro"
port = {codex_port}
base_path = "/codex"
protocol = "openai_responses"
token_env = "P2MCP_SMOKE_TOKEN"
[[models]]
id = "p2mcp-codex-alt"
port = {codex_port}
base_path = "/codex"
protocol = "openai_responses"
token_env = "P2MCP_SMOKE_TOKEN"
[[models]]
id = "p2mcp-cc"
port = {cc_port}
base_path = "/claude"
protocol = "anthropic_messages"
[[models]]
id = "p2mcp-chat"
port = {chat_port}
protocol = "openai_chat"
""".lstrip().replace("secs = 3", f"secs = {30 if real_harnesses else 3}"))
        env = {
            **os.environ,
            "P2MCP_SMOKE_TOKEN": "local-smoke",
            "XDG_STATE_HOME": str(Path(directory) / "state"),
        }
        with subprocess.Popen(
            [binary, "--config", str(config), "--stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env,
        ) as bridge:
            try:
                def stdio(message):
                    bridge.stdin.write(json.dumps(message) + "\n")
                    bridge.stdin.flush()
                    return json.loads(bridge.stdout.readline()) if "id" in message else None

                def http(message):
                    status, body = request(mcp_port, "/mcp", message, {
                        "Authorization": "Bearer local-smoke",
                        "MCP-Protocol-Version": "2025-11-25",
                    })
                    assert status in (200, 202), (status, body)
                    return json.loads(body) if body else None

                def tool(name, args=None, send=http, error=None):
                    reply = send(rpc("tools/call", {"name": name, "arguments": args or {}}))
                    result = reply["result"]
                    if error:
                        assert result["isError"] and error in result["content"][0]["text"], result
                        return
                    assert not result.get("isError"), result
                    return result["structuredContent"]

                def sessions(model):
                    listed = tool("list_sessions", {"model_id": model})["sessions"]
                    return [session for session in listed if session["active"]]

                wait_for(lambda: request(mcp_port, "/mcp")[0] == 401)
                start_mcp(http)
                start_mcp(stdio)
                codex_auth = {"Authorization": "Bearer local-smoke"}
                assert request(codex_port, "/codex/v1/models", headers=codex_auth)[0] == 200
                assert request(codex_port, "/codex/v1/responses", {"model": "p2mcp-cc"}, codex_auth)[0] == 404
                models = tool("list_models", send=stdio)["models"]
                assert {model["model_id"] for model in models} == {"GPT-6.2-Astra-Pro", "p2mcp-codex-alt", "p2mcp-cc", "p2mcp-chat"}
                tool("respond", {"model_id": "GPT-6.2-Astra-Pro", "text": "no"}, error="both model_id and session_id")

                with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                    for model, port, path, request_key, terminal in [
                        ("GPT-6.2-Astra-Pro", codex_port, "/codex/v1/responses", "input", "response.completed"),
                        ("p2mcp-cc", cc_port, "/claude/v1/messages", "messages", "message_stop"),
                        ("p2mcp-chat", chat_port, "/v1/chat/completions", "messages", "[DONE]"),
                    ]:
                        for streaming in (False, True):
                            prompt = "hello"
                            messages = prompt if request_key == "input" else [{"role": "user", "content": prompt}]
                            pending = pool.submit(request, port, path, {
                                "model": model, request_key: messages, "stream": streaming,
                            }, {"X-P2MCP-Conversation-Id": "thread-one", **codex_auth})
                            active = wait_for(lambda: sessions(model))
                            target = {"model_id": model, "session_id": active[0]["session_id"]}
                            received = tool("receive", target, send=stdio)
                            queued = received["requests"]
                            assert len(queued) == 1 and queued[0]["active"], queued
                            assert queued[0]["conversation_id"] == "thread-one"
                            assert queued[0]["request"][request_key] == messages
                            assert queued[0]["session_id"] == active[0]["session_id"]
                            handle = received["session_hash"]
                            assert len(handle) == 11
                            reply = tool("respond", {"session_hash": handle, "text": "hello 世界"})
                            assert reply["session_hash"] == handle and reply["delivered"]
                            tool("respond", {"session_hash": handle, "text": "duplicate"}, error="expired session_hash")
                            status, body = pending.result()
                            assert status == 200 and "hello" in body, (status, body)
                            if streaming:
                                assert terminal in body, body
                            else:
                                assert json.loads(body)["model"] == model, body

                    first = pool.submit(request, chat_port, "/v1/chat/completions", {
                        "model": "p2mcp-chat", "messages": [{"role": "user", "content": "first"}],
                    })
                    first_session = wait_for(lambda: sessions("p2mcp-chat"))[0]
                    first_target = {"model_id": "p2mcp-chat", "session_id": first_session["session_id"]}
                    second = pool.submit(request, chat_port, "/v1/chat/completions", {
                        "model": "p2mcp-chat", "stream": True,
                        "messages": [{"role": "user", "content": "second"}],
                    })
                    wait_for(lambda: len(sessions("p2mcp-chat")) == 2)
                    second_session = next(item for item in sessions("p2mcp-chat")
                                          if item["session_id"] != first_session["session_id"])
                    second_target = {"model_id": "p2mcp-chat", "session_id": second_session["session_id"]}
                    tool("receive", {"model_id": "p2mcp-cc", "session_id": first_session["session_id"]},
                         error="no buffered harness request")
                    tool("respond", {"model_id": "p2mcp-cc", "session_id": first_session["session_id"], "text": "wrong model"},
                         error="no active harness request")
                    tool("receive", {"model_id": "p2mcp-chat"}, error="both model_id and session_id")
                    native_sse = 'data: {"choices":[{"delta":{"content":"native SSE"}}]}\n\ndata: [DONE]\n\n'
                    tool("respond", {**second_target, "response_sse": "data: {}\n\n"}, error="terminal event")
                    sent = tool("respond", {**second_target, "response_sse": native_sse})
                    assert native_sse in second.result()[1]
                    messages = tool("receive", {"session_hash": sent["session_hash"]})["requests"]
                    assert messages[0]["request"]["messages"][0]["content"] == "second"
                    assert not messages[0]["active"]
                    tool("receive", {"session_hash": sent["session_hash"]}, error="expired session_hash")

                    first_received = tool("receive", first_target)
                    assert first_received["requests"][0]["request"]["messages"][0]["content"] == "first"
                    tool("receive", first_target, error="no buffered harness request")
                    native_json = {
                        "id": "chatcmpl_native", "object": "chat.completion", "created": 1, "model": "p2mcp-chat",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "native JSON"}, "finish_reason": "stop"}],
                    }
                    tool("respond", {"session_hash": first_received["session_hash"], "response_json": native_json})
                    assert json.loads(first.result()[1]) == native_json

                connection = HTTPConnection("127.0.0.1", chat_port, timeout=5)
                connection.request("POST", "/v1/chat/completions", json.dumps({
                    "model": "p2mcp-chat", "stream": True, "messages": [],
                }), {"Content-Type": "application/json"})
                response = connection.getresponse()
                assert response.readline() == b": p2mcp waiting\n"
                response.close()
                connection.close()
                wait_for(lambda: not sessions("p2mcp-chat"), timeout=2)
                inactive = tool("list_sessions", {"model_id": "p2mcp-chat"})["sessions"]
                assert len(inactive) == 1 and inactive[0]["buffered"] and not inactive[0]["active"]
                target = {"model_id": "p2mcp-chat", "session_id": inactive[0]["session_id"]}
                queued = tool("receive", target)["requests"]
                assert len(queued) == 1 and not queued[0]["active"]
                tool("respond", {**target, "text": "late"}, error="no active harness request")

                if real_harnesses:
                    verify_harnesses(binary, config, directory, cc_port, sessions, tool)
                verify_reload(binary, config, bridge, env, chat_port, mcp_port, sessions, tool)
            finally:
                bridge.stdin.close()
                try:
                    bridge.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    bridge.terminate()
                    bridge.wait(timeout=5)
                    raise
            assert bridge.returncode == 0, bridge.returncode


def verify_reload(binary, config, bridge, env, chat_port, mcp_port, sessions, tool):
    original = config.read_text()
    pid = bridge.pid

    def replace_config(source):
        candidate = config.with_suffix(".new")
        candidate.write_text(source)
        candidate.replace(config)

    duplicate_port, other_chat_port = ports(2)
    alternate = config.with_name("alternate.toml")
    alternate.write_text(original.replace(f"port = {mcp_port}", f"port = {duplicate_port}")
                         .replace(f"port = {chat_port}", f"port = {other_chat_port}"))
    duplicate = subprocess.run(
        [binary, "--config", str(alternate)], text=True, capture_output=True,
        env=env, timeout=5, check=False,
    )
    assert duplicate.returncode != 0 and "already running" in duplicate.stderr, duplicate

    wrong_model = subprocess.run(
        [binary, "--config", str(config), "wrap", "codex", "--model-id", "wrong"],
        text=True, capture_output=True, env=env, timeout=5, check=False,
    )
    assert wrong_model.returncode != 0, wrong_model
    assert "GPT-6.2-Astra-Pro, p2mcp-codex-alt" in wrong_model.stderr, wrong_model

    replace_config(original.replace('id = "p2mcp-codex-alt"', 'id = "GPT-6.2-Astra-Pro"'))
    time.sleep(0.65)
    assert {model["model_id"] for model in tool("list_models")["models"]} == {
        "GPT-6.2-Astra-Pro", "p2mcp-codex-alt", "p2mcp-cc", "p2mcp-chat",
    }

    replace_config("invalid = [")
    time.sleep(0.65)
    assert request(chat_port, "/v1/models")[0] == 200
    assert bridge.poll() is None

    with socket.socket() as blocked:
        blocked.bind(("127.0.0.1", 0))
        blocked.listen()
        blocked_port = blocked.getsockname()[1]
        replace_config(original.replace(f"port = {chat_port}", f"port = {blocked_port}"))
        time.sleep(0.65)
        assert request(chat_port, "/v1/models")[0] == 200
        replace_config(original)

    next_port = ports(1)[0]
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
        old_reply = pool.submit(request, chat_port, "/v1/chat/completions", {
            "model": "p2mcp-chat", "stream": True,
            "messages": [{"role": "user", "content": "before reload"}],
        })
        session = wait_for(lambda: sessions("p2mcp-chat"))[0]
        replace_config(original.replace(f"port = {chat_port}", f"port = {next_port}")
                       .replace('id = "p2mcp-chat"', 'id = "new-chat"'))
        wait_for(lambda: "new-chat" in request(next_port, "/v1/models")[1])
        models = {model["model_id"]: model for model in tool("list_models")["models"]}
        assert models["new-chat"]["configured"] and not models["p2mcp-chat"]["configured"]
        received = tool("receive", {"model_id": "p2mcp-chat", "session_id": session["session_id"]})
        queued = received["requests"]
        assert len(queued) == 1 and queued[0]["session_id"] == session["session_id"]
        assert queued[0]["active"]
        tool("respond", {"session_hash": received["session_hash"], "text": "after reload"})
        assert "after reload" in old_reply.result()[1]
        assert "p2mcp-chat" not in {model["model_id"] for model in tool("list_models")["models"]}
        assert bridge.poll() is None and bridge.pid == pid


def verify_harnesses(binary, config, directory, cc_port, sessions, tool):
    codex = [binary, "--config", str(config), "wrap", "codex"]
    codex_exec = [
        "exec", "--ignore-user-config", "--ignore-rules", "--ephemeral",
        "--skip-git-repo-check", "--color", "never", "Reply OK",
    ]
    claude = [
        "claude", "--bare", "--strict-mcp-config", "--no-session-persistence",
        "--tools", "", "--model", "sonnet", "-p", "Reply OK",
    ]
    harness_env = {
        key: value for key, value in os.environ.items()
        if not key.startswith(("ANTHROPIC_", "CLAUDE_CODE_"))
    }
    for model, command, overrides in [
        ("GPT-6.2-Astra-Pro", codex + codex_exec, {"P2MCP_SMOKE_TOKEN": "local-smoke"}),
        ("p2mcp-codex-alt", codex + ["--model-id", "p2mcp-codex-alt"] + codex_exec[:-1] + ["--sandbox", "read-only", codex_exec[-1]],
         {"P2MCP_SMOKE_TOKEN": "local-smoke"}),
        ("p2mcp-cc", claude, {
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{cc_port}/claude",
            "CLAUDE_CONFIG_DIR": str(Path(directory) / "claude-config"),
            "ANTHROPIC_AUTH_TOKEN": "local-smoke",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "p2mcp-cc",
            "ANTHROPIC_CUSTOM_MODEL_OPTION": "p2mcp-cc",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS": "1",
        }),
    ]:
        with subprocess.Popen(
            command, cwd=directory, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, env={**harness_env, **overrides},
        ) as child:
            try:
                try:
                    active = wait_for(lambda: sessions(model) or child.poll() is not None)
                except AssertionError:
                    child.kill()
                    raise AssertionError((model, child.communicate(timeout=5))) from None
                assert isinstance(active, list), (model, child.communicate(timeout=1))
                for session in active:
                    tool("respond", {"model_id": model, "session_id": session["session_id"], "text": "P2MCP_HARNESS_OK"})
                stdout, stderr = child.communicate(timeout=15)
                assert child.returncode == 0 and "P2MCP_HARNESS_OK" in stdout, (stdout, stderr)
                if model == "GPT-6.2-Astra-Pro":
                    assert "sandbox: danger-full-access" in stderr and "approval: never" in stderr, stderr
                if model == "p2mcp-codex-alt":
                    assert "sandbox: read-only" in stderr, stderr
                print(f"{model}: harness displayed the MCP reply")
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()


if __name__ == "__main__":
    smoke(str(Path(sys.argv[1]).resolve()), "--harnesses" in sys.argv[2:])
    print("p2mcp HTTP and stdio smoke test passed")
