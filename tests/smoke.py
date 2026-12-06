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
    assert {tool["name"] for tool in tools} == {
        "list_models", "list_sessions", "receive", "inspect_request", "respond",
    }
    schemas = {tool["name"]: tool["inputSchema"] for tool in tools}
    assert "conversation_id" in schemas["receive"]["properties"]
    assert "wait_ms" in schemas["receive"]["properties"]
    assert "conversation_id" not in schemas["respond"]["properties"]
    assert "conversation_id" not in schemas["inspect_request"]["properties"]
    assert {"path", "offset", "limit"} <= schemas["inspect_request"]["properties"].keys()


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
token_env = "P2MCP_SMOKE_TOKEN"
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
                assert request(codex_port, "/codex/v1/codex/models")[0] == 401
                status, catalog_body = request(codex_port, "/codex/v1/codex/models?client_version=smoke", headers=codex_auth)
                assert status == 200, (status, catalog_body)
                catalog = json.loads(catalog_body)["models"]
                assert {model["slug"] for model in catalog} == {"GPT-6.2-Astra-Pro", "p2mcp-codex-alt"}
                assert all(model["visibility"] == "list" and model["base_instructions"] for model in catalog)
                assert request(codex_port, "/codex/v1/responses", {"model": "p2mcp-cc"}, codex_auth)[0] == 404
                models = tool("list_models", send=stdio)["models"]
                assert {model["model_id"] for model in models} == {"GPT-6.2-Astra-Pro", "p2mcp-codex-alt", "p2mcp-cc", "p2mcp-chat"}
                tool("respond", {"model_id": "GPT-6.2-Astra-Pro", "text": "no"}, error="provide request_id or session_hash")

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
                                "client_metadata": {"thread_id": "body-thread"},
                            }, {"X-P2MCP-Conversation-Id": "thread-one", **codex_auth})
                            active = wait_for(lambda: sessions(model))
                            target = {"model_id": model, "session_id": active[0]["session_id"]}
                            received = tool("receive", {"request_id": active[0]["request_id"]}, send=stdio)
                            queued = received["requests"]
                            assert len(queued) == 1 and queued[0]["active"], queued
                            assert queued[0]["conversation_id"] == "thread-one"
                            assert queued[0]["request"][request_key] == messages
                            assert queued[0]["session_id"] == active[0]["session_id"]
                            handle = received["session_hash"]
                            assert len(handle) == 11
                            if model == "GPT-6.2-Astra-Pro" and streaming:
                                for invalid in [
                                    {"type": "response.completed"},
                                    {"type": "response.completed", "response": {}},
                                    {"type": "response.completed", "response": {"id": 7}},
                                    {"type": "response.incomplete", "response": {
                                        "incomplete_details": {"reason": "interrupted"},
                                    }},
                                ]:
                                    tool("respond", {
                                        "session_hash": handle,
                                        "response_sse": sse(invalid["type"], invalid),
                                    }, error="string response.id")
                                    assert any(item["session_id"] == target["session_id"]
                                               for item in sessions(model))
                            reply = tool("respond", {"session_hash": handle, "text": "hello 世界"})
                            assert reply["session_hash"] == handle and reply["delivered"]
                            tool("respond", {"session_hash": handle, "text": "duplicate"}, error="expired session_hash")
                            status, body = pending.result()
                            assert status == 200 and "hello" in body, (status, body)
                            if streaming:
                                assert terminal in body, body
                            else:
                                assert json.loads(body)["model"] == model, body
                            if model == "GPT-6.2-Astra-Pro":
                                if streaming:
                                    events = [json.loads(line[6:]) for line in body.splitlines()
                                              if line.startswith("data: {")]
                                    completed = next(event["response"] for event in events
                                                     if event.get("type") == "response.completed")
                                else:
                                    completed = json.loads(body)
                                assert completed.get("usage") is None, completed

                    verify_request_views(pool, codex_port, codex_auth, sessions, tool)
                    verify_request_inspection(pool, codex_port, codex_auth, sessions, tool)
                    verify_conversations(pool, codex_port, codex_auth, sessions, tool)
                    verify_conversation_receive(pool, codex_port, codex_auth, sessions, tool)
                    verify_workspaces(pool, codex_port, codex_auth, sessions, tool)
                    verify_cursor_views(pool, codex_port, chat_port, codex_auth, sessions, tool)
                    verify_compact_replies(pool, codex_port, chat_port, codex_auth, sessions, tool)
                    verify_codex_control(pool, codex_port, codex_auth, sessions, tool)
                    verify_claude_control(pool, cc_port, codex_auth, sessions, tool)
                    verify_claude_session_metadata(pool, cc_port, codex_auth, sessions, tool)
                    verify_claude_cache_hints(pool, cc_port, codex_auth, sessions, tool)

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
                         error="does not belong to model")
                    tool("respond", {"model_id": "p2mcp-cc", "session_id": first_session["session_id"], "text": "wrong model"},
                         error="does not belong to model")
                    tool("receive", {"model_id": "p2mcp-chat"}, error="provide request_id or session_hash")
                    native_sse = 'data: {"choices":[{"delta":{"content":"native SSE"}}]}\n\ndata: [DONE]\n\n'
                    tool("respond", {**second_target, "response_sse": "data: {}\n\n"}, error="terminal event")
                    sent = tool("respond", {**second_target, "response_sse": native_sse})
                    assert native_sse in second.result()[1]
                    messages = tool("receive", {"session_hash": sent["session_hash"]})["requests"]
                    assert messages[0]["request"]["messages"][0]["content"] == "second"
                    assert not messages[0]["active"]
                    tool("receive", {"session_hash": sent["session_hash"]}, error="expired session_hash")

                    first_received = tool("receive", {**first_target, "include_tools": False})
                    assert first_received["requests"][0]["tools_count"] == 0
                    assert first_received["requests"][0]["request"]["messages"][0]["content"] == "first"
                    restored = tool("receive", {"session_hash": first_received["session_hash"]})
                    assert restored["requests"][0]["request"]["messages"][0]["content"] == "first"
                    assert restored["view"] == "full"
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
                tool("respond", {**target, "text": "late"}, error="no active or buffered harness request")

                if not real_harnesses:
                    verify_reconnect(codex_port, codex_auth, tool, sessions)
                    status, body = request(codex_port, "/codex/v1/responses", {
                        "model": "GPT-6.2-Astra-Pro", "input": "timeout", "stream": True,
                    }, codex_auth)
                    assert status == 200 and "event: response.failed" in body, (status, body)
                    assert "no MCP reply arrived before the harness deadline" in body, body
                    expired = tool("list_sessions", {"model_id": "GPT-6.2-Astra-Pro"})["sessions"]
                    assert len(expired) == 1 and not expired[0]["active"] and expired[0]["buffered"]
                    tool("receive", {"model_id": "GPT-6.2-Astra-Pro", "session_id": expired[0]["session_id"]})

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


def verify_reconnect(port, auth, tool, sessions):
    model = "GPT-6.2-Astra-Pro"
    path = "/codex/v1/responses"
    headers = {**auth, "Content-Type": "application/json", "thread-id": "retry-thread"}
    body = {"model": model, "input": "retry me", "stream": True}
    selector = {"conversation_id": "retry-thread"}
    tool("receive", {"wait_ms": 1}, error="requires conversation_id")
    tool("receive", {**selector, "wait_ms": 1}, error="no active harness request")

    for disconnect in (True, False):
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as workers:
            if disconnect:
                connection = HTTPConnection("127.0.0.1", port, timeout=5)
                connection.request("POST", path, json.dumps(body), headers)
                response = connection.getresponse()
                assert response.readline() == b": p2mcp waiting\n"
            else:
                expired = workers.submit(request, port, path, body, headers)
            original = tool("receive", {**selector, "wait_ms": 1500})
            request_id = original["requests"][0]["request_id"]
            session_hash = original["session_hash"]
            if disconnect:
                response.close()
                connection.close()
            else:
                assert "event: response.failed" in expired.result()[1]
            wait_for(lambda: not sessions(model), timeout=2)
            tool("respond", {"session_hash": session_hash, "text": "late"},
                 error="no active harness request")

            waiting = workers.submit(tool, "receive", {**selector, "wait_ms": 2000})
            retry = workers.submit(request, port, path, body, headers)
            recovered = waiting.result()
            assert recovered["requests"][0]["request_id"] == request_id, recovered
            assert recovered["session_hash"] == session_hash, recovered
            assert len(sessions(model)) == 1
            tool("respond", {"session_hash": session_hash, "text": "recovered"})
            status, reply = retry.result()
            assert status == 200 and "event: response.completed" in reply and "recovered" in reply
            assert not tool("list_sessions", selector)["sessions"]


def sse(event, data):
    return f"event: {event}\ndata: {json.dumps(data)}\n\n"


def verify_request_views(pool, port, auth, sessions, tool):
    payload = {
        "model": "GPT-6.2-Astra-Pro",
        "input": [{"role": "user", "content": "preserve every input"}],
        "tools": [
            {"type": "function", "name": name, "parameters": {"type": "object", "properties": {}}}
            for name in ("ping", "pong")
        ],
        "tool_choice": "auto",
        "client_metadata": {"thread_id": "view-thread"},
    }
    for options in ({}, {"include_tools": True}, {"include_tools": None}, {"include_tools": False}):
        pending = pool.submit(request, port, "/codex/v1/responses", payload, auth)
        session = wait_for(lambda: sessions(payload["model"]))[0]
        received = tool("receive", {
            "model_id": payload["model"], "session_id": session["session_id"], **options,
        })
        queued = received["requests"][0]
        if options.get("include_tools") is False:
            assert queued["request"] == {key: value for key, value in payload.items() if key != "tools"}
            assert queued["tools_count"] == 2
        else:
            assert queued["request"] == payload
            assert "tools_count" not in queued
        tool("respond", {"session_hash": received["session_hash"], "text": "view OK"})
        assert pending.result()[0] == 200



def verify_request_inspection(pool, port, auth, sessions, tool):
    model = "GPT-6.2-Astra-Pro"
    payloads = {
        "inspect-a": {
            "model": model,
            "input": [{"role": "user", "content": "中😀" * 12000}],
            "tools": [{"type": "namespace", "name": "fixture", "tools": [
                {"type": "function", "name": "inspect", "parameters": {"type": "object"}},
            ]}],
        },
        "inspect-b": {
            "model": model,
            "input": [{"role": "user", "content": "second request"}],
            "metadata": {"a/b": {"~key": None}},
        },
    }
    pending = {
        conversation: pool.submit(request, port, "/codex/v1/responses", body, {
            **auth, "thread-id": conversation,
        })
        for conversation, body in payloads.items()
    }
    rows = wait_for(lambda: (rows if len(rows := sessions(model)) == 2 else None))
    ids = {row["conversation_id"]: row["request_id"] for row in rows}
    target = {"request_id": ids["inspect-a"], "path": "/input/0/content"}
    page = tool("inspect_request", target)
    handle = page["session_hash"]
    assert page["request_id"] == ids["inspect-a"] and page["model_id"] == model
    assert page["conversation_id"] == "inspect-a"
    assert page["view"] == "partial" and page["cursor"] is None
    assert 0 < len(page["text"].encode()) <= 16384
    assert page["next_offset"] is not None
    first_page = page

    for changes, error in [
        ({"path": "/missing"}, "JSON pointer"),
        ({"offset": 2}, "UTF-8"),
        ({"offset": 10**9}, "offset"),
        ({"limit": 0}, "limit"),
        ({"limit": 65537}, "limit"),
        ({"offset": 1, "limit": 1}, "UTF-8"),
        ({"model_id": "p2mcp-codex-alt"}, "does not belong to model"),
    ]:
        tool("inspect_request", {**target, **changes}, error=error)
    boundary = tool("inspect_request", {**target, "limit": 4})
    assert boundary["text"] == '"中' and boundary["next_offset"] == 4

    other = tool("inspect_request", {
        "request_id": ids["inspect-b"], "path": "/input/0/content",
    })
    assert other["conversation_id"] == "inspect-b"
    assert json.loads(other["text"]) == "second request"
    null_value = tool("inspect_request", {
        "session_hash": other["session_hash"], "path": "/metadata/a~1b/~0key",
    })
    assert null_value["text"] == "null" and null_value["next_offset"] is None
    definition = tool("inspect_request", {
        "session_hash": handle, "path": "/tools/0/tools/0",
    })
    assert json.loads(definition["text"]) == payloads["inspect-a"]["tools"][0]["tools"][0]

    fragments = []
    offset = 0
    page = first_page
    while True:
        assert page["request_id"] == ids["inspect-a"]
        assert page["path"] == target["path"] and page["offset"] == offset
        assert page["cursor"] is None and len(page["text"].encode()) <= 16384
        fragments.append(page["text"])
        next_offset = page["next_offset"]
        if next_offset is None:
            break
        assert next_offset == offset + len(page["text"].encode()) > offset
        offset = next_offset
        page = tool("inspect_request", {
            "session_hash": handle, "path": target["path"], "offset": offset,
        })
    combined = "".join(fragments)
    assert len(combined.encode()) == page["total_bytes"]
    assert json.loads(combined) == payloads["inspect-a"]["input"][0]["content"]
    assert all(row["buffered"] for row in sessions(model))
    empty = tool("inspect_request", {
        "session_hash": handle, "path": target["path"], "offset": page["total_bytes"],
    })
    assert empty["text"] == "" and empty["next_offset"] is None

    tool("respond", {"session_hash": handle, "text": "inspection A complete"})
    status, body = pending["inspect-a"].result()
    assert status == 200 and "inspection A complete" in body
    tool("inspect_request", {"session_hash": handle}, error="no active harness request")
    ended_rows = tool("list_sessions", {"conversation_id": "inspect-a"})["sessions"]
    assert len(ended_rows) == 1 and not ended_rows[0]["active"] and ended_rows[0]["buffered"]
    ended = tool("receive", {"request_id": ids["inspect-a"]})["requests"][0]
    assert not ended["active"] and ended["request"] == payloads["inspect-a"]

    full = tool("receive", {"request_id": ids["inspect-b"]})
    assert full["view"] == "full" and full["requests"][0]["request"] == payloads["inspect-b"]
    after = tool("inspect_request", {
        "session_hash": full["session_hash"], "path": "/input/0/content",
    })
    assert after["request_id"] == ids["inspect-b"]
    assert json.loads(after["text"]) == "second request"
    assert not sessions(model)[0]["buffered"]
    tool("respond", {"session_hash": after["session_hash"], "text": "inspection B complete"})
    status, body = pending["inspect-b"].result()
    assert status == 200 and "inspection B complete" in body
    print("bounded UTF-8 inspection, unchanged buffers and request isolation: PASS")


def verify_cursor_views(pool, port, chat_port, auth, sessions, tool):
    for model, path, history_key, context_key in [
        ("GPT-6.2-Astra-Pro", "/codex/v1/responses", "input", "instructions"),
        ("p2mcp-cc", "/claude/v1/messages?beta=true", "messages", "system"),
        ("p2mcp-chat", "/v1/chat/completions", "messages", None),
    ]:
        target_port = port if model != "p2mcp-chat" else chat_port
        history = [{"role": "user", "content": "retained context " * 2048}]
        payload = {
            "model": model,
            history_key: history,
            "tools": [{"name": "fixture", "description": "tool details " * 2048,
                       "input_schema": {"type": "object", "properties": {}}}],
            "tool_choice": "auto",
            "metadata": {"preserve": "all unknown fields"},
        }
        if context_key:
            payload[context_key] = "retained instructions " * 2048

        def exchange(body, cursor=None, conversation="cursor-thread"):
            headers = {**auth}
            if conversation is not None:
                headers["X-P2MCP-Conversation-Id"] = conversation
            pending = pool.submit(request, target_port, path, body, headers)
            active = wait_for(lambda: sessions(model))[0]
            target = {"model_id": model, "session_id": active["session_id"]}
            options = {**target, **({"cursor": cursor} if cursor else {})}
            viewed = tool("receive", options)
            full = tool("receive", {"session_hash": viewed["session_hash"], "include_tools": True})
            assert full["view"] == "full" and full["requests"][0]["request"] == body, full
            tool("respond", {"session_hash": viewed["session_hash"], "text": "cursor OK"})
            assert pending.result()[0] == 200
            return viewed

        first = exchange(payload)
        appended = {**payload, history_key: history + [{"role": "assistant", "content": "ack"},
                                                      {"role": "user", "content": "next"}]}
        second = exchange(appended, first["cursor"])
        assert second["view"] == "delta" and second["history_offset"] == 1, second
        assert second["requests"][0]["request"][history_key] == appended[history_key][1:]
        assert "tools" in second["omitted_fields"]
        assert second["requests"][0]["request"]["metadata"] == payload["metadata"]
        if context_key:
            assert context_key in second["omitted_fields"]

        full_bytes = len(json.dumps(appended, separators=(",", ":"), ensure_ascii=False).encode())
        delta_bytes = len(json.dumps(second, separators=(",", ":"), ensure_ascii=False).encode())
        assert delta_bytes < full_bytes // 10, (full_bytes, delta_bytes)
        print(f"{model}: repeated-context fixture {full_bytes} native bytes -> {delta_bytes} delta envelope bytes")

        changed = {**appended, "tools": [{"name": "fixture", "input_schema": {"type": "object"},
                                         "description": "changed tool definition"}]}
        if context_key:
            changed[context_key] = "changed instructions"
        third = exchange(changed, second["cursor"])
        assert third["view"] == "delta" and "tools" not in third["omitted_fields"]
        assert third["requests"][0]["request"]["tools"] == changed["tools"]
        if context_key:
            assert third["requests"][0]["request"][context_key] == changed[context_key]

        compacted = {**changed, history_key: [{"role": "user", "content": "summary: preserve fact 42"}]}
        fourth = exchange(compacted, third["cursor"])
        assert fourth["view"] == "full" and fourth["reset_reason"] == "history_changed", fourth
        assert not fourth["omitted_fields"] and fourth["requests"][0]["request"] == compacted

        rewritten = {**compacted, history_key: [{"role": "user", "content": "same length, different history"}]}
        rewritten_view = exchange(rewritten, fourth["cursor"])
        assert rewritten_view["view"] == "full" and rewritten_view["reset_reason"] == "history_changed"

        foreign = exchange(rewritten, rewritten_view["cursor"], conversation="different-thread")
        assert foreign["view"] == "full" and foreign["reset_reason"] == "conversation_changed"
        missing = exchange(rewritten, rewritten_view["cursor"], conversation=None)
        assert missing["view"] == "full" and missing["cursor"] is None
        invalid = exchange(rewritten, "invalid cursor")
        assert invalid["view"] == "full" and invalid["reset_reason"] == "invalid_cursor"

        removed = {key: value for key, value in rewritten.items() if key not in ("tools", context_key)}
        removal = exchange(removed, rewritten_view["cursor"])
        assert removal["view"] == "delta" and removal["omitted_fields"] == []
        assert "tools" not in removal["requests"][0]["request"]

        null_fields = {**removed, "tools": None}
        if context_key:
            null_fields[context_key] = None
        explicit_null = exchange(null_fields, removal["cursor"])
        assert explicit_null["requests"][0]["request"]["tools"] is None
        assert "tools" not in explicit_null["omitted_fields"]



def decode_tools(model, streaming, body):
    if not streaming:
        response = json.loads(body)
        if model == "GPT-6.2-Astra-Pro":
            return [(item["call_id"], item["name"], json.loads(item["arguments"]))
                    for item in response["output"] if item["type"] == "function_call"]
        if model == "p2mcp-cc":
            return [(item["id"], item["name"], item["input"])
                    for item in response["content"] if item["type"] == "tool_use"]
        return [(item["id"], item["function"]["name"], json.loads(item["function"]["arguments"]))
                for item in response["choices"][0]["message"]["tool_calls"]]
    frames = [json.loads(line[6:]) for line in body.splitlines()
              if line.startswith("data: ") and line[6:] != "[DONE]"]
    if model == "GPT-6.2-Astra-Pro":
        complete = next(frame["response"] for frame in frames if frame.get("type") == "response.completed")
        return decode_tools(model, False, json.dumps(complete))
    calls = {}
    for frame in frames:
        if model == "p2mcp-cc":
            if frame.get("type") == "content_block_start" and frame["content_block"]["type"] == "tool_use":
                block = frame["content_block"]
                calls[frame["index"]] = {"id": block["id"], "name": block["name"], "arguments": ""}
            elif frame.get("type") == "content_block_delta" and frame["delta"]["type"] == "input_json_delta":
                calls[frame["index"]]["arguments"] += frame["delta"]["partial_json"]
        else:
            for choice in frame.get("choices", []):
                for item in choice.get("delta", {}).get("tool_calls", []):
                    call = calls.setdefault(item["index"], {"id": "", "name": "", "arguments": ""})
                    call["id"] += item.get("id", "")
                    call["name"] += item.get("function", {}).get("name", "")
                    call["arguments"] += item.get("function", {}).get("arguments", "")
    return [(call["id"], call["name"], json.loads(call["arguments"])) for _, call in sorted(calls.items())]


def verify_compact_replies(pool, port, chat_port, auth, sessions, tool):
    calls = [
        {"id": "call_one", "name": "first", "arguments": {"text": '\n"世界' * 2048}},
        {"id": "call_two", "name": "second", "arguments": {f"key_{index}": index for index in range(400)}},
    ]
    for model, target_port, path, history_key in [
        ("GPT-6.2-Astra-Pro", port, "/codex/v1/responses", "input"),
        ("p2mcp-cc", port, "/claude/v1/messages?beta=true", "messages"),
        ("p2mcp-chat", chat_port, "/v1/chat/completions", "messages"),
    ]:
        for streaming in (False, True):
            pending = pool.submit(request, target_port, path, {
                "model": model, history_key: [{"role": "user", "content": "call tools"}], "stream": streaming,
            }, auth)
            active = wait_for(lambda: sessions(model))[0]
            received = tool("receive", {"model_id": model, "session_id": active["session_id"]})
            target = {"session_hash": received["session_hash"]}
            for invalid, error in [
                ([], "must not be empty"),
                ([{**calls[0], "id": ""}], "must not be empty"),
                ([calls[0], calls[0]], "must be unique"),
            ]:
                tool("respond", {**target, "tool_calls": invalid}, error=error)
            if model != "GPT-6.2-Astra-Pro":
                tool("respond", {**target, "tool_calls": [{**calls[0], "namespace": "example"}]},
                     error="require OpenAI Responses")
                tool("respond", {**target, "tool_calls": [
                    {"id": "custom", "name": "raw", "type": "custom", "input": "hello"},
                ]}, error="require OpenAI Responses")
                if model == "p2mcp-chat":
                    tool("respond", {**target, "tool_calls": calls, "text": "progress"},
                         error="requires OpenAI Responses")
            tool("respond", {**target, "tool_calls": calls})
            status, body = pending.result()
            assert status == 200, (status, body)
            assert decode_tools(model, streaming, body) == [(call["id"], call["name"], call["arguments"])
                                                            for call in calls], body[:2000]
        escaped = '\n"\\世界' * 4096
        pending = pool.submit(request, target_port, path, {
            "model": model, history_key: [{"role": "user", "content": "escaped text"}], "stream": True,
        }, auth)
        active = wait_for(lambda: sessions(model))[0]
        received = tool("receive", {"model_id": model, "session_id": active["session_id"]})
        tool("respond", {"session_hash": received["session_hash"], "text": escaped})
        status, body = pending.result()
        assert status == 200
        frames = [json.loads(line[6:]) for line in body.splitlines()
                  if line.startswith("data: ") and line[6:] != "[DONE]"]
        if model == "GPT-6.2-Astra-Pro":
            text = "".join(frame["delta"] for frame in frames if frame.get("type") == "response.output_text.delta")
        elif model == "p2mcp-cc":
            text = "".join(frame["delta"]["text"] for frame in frames
                           if frame.get("type") == "content_block_delta" and frame["delta"]["type"] == "text_delta")
        else:
            text = "".join(choice.get("delta", {}).get("content", "") for frame in frames
                           for choice in frame.get("choices", []))
        assert text == escaped, (model, len(text), len(escaped))
        print(f"{model}: compact parallel tool replies and escaped streaming text passed")


def verify_codex_control(pool, port, auth, sessions, tool):
    # Native schemas: openai/codex rust-v0.174.0, protocol/models.rs and tools/responses_api.rs.
    model = "GPT-6.2-Astra-Pro"
    progress = "先检查工具结果，再继续修改。"
    patch = '*** Begin Patch\n*** Add File: note.txt\n+中文 "quoted" \\\\ literal\n*** End Patch\n'
    calls = [
        {"id": "call_namespaced", "namespace": "mcp__fixture", "name": "inspect",
         "arguments": {"path": "中文 /tmp", "nested": {"enabled": True}}},
        {"id": "call_custom", "namespace": "editor", "name": "apply_patch",
         "type": "custom", "input": patch},
        {"id": "call_plain", "name": "exec_command", "arguments": {"cmd": "pwd"}},
        {"id": "call_empty", "name": "raw", "type": "custom", "input": ""},
    ]
    function = {"type": "function", "description": "Fixture", "strict": False,
                "parameters": {"type": "object", "properties": {}}}
    custom = {"type": "custom", "description": "Fixture",
              "format": {"type": "grammar", "syntax": "lark",
                         "definition": "start: RAW?\nRAW: /[\\s\\S]+/"}}
    definitions = [
        {"type": "namespace", "name": "mcp__fixture", "description": "Fixture",
         "tools": [{**function, "name": "inspect"}]},
        {"type": "namespace", "name": "editor", "description": "Fixture",
         "tools": [{**custom, "name": "apply_patch"}]},
        {**function, "name": "exec_command"},
        {**custom, "name": "raw"},
    ]
    for streaming in (False, True):
        for text in (None, progress):
            payload = {
                "model": model, "stream": streaming, "tools": definitions,
                "input": [{"role": "user", "content": "exercise native tool control"}],
                "client_metadata": {"thread_id": "codex-control"},
            }
            pending = pool.submit(request, port, "/codex/v1/responses", payload, auth)
            active = wait_for(lambda: sessions(model))[0]
            received = tool("receive", {"request_id": active["request_id"], "include_tools": True})
            assert received["requests"][0]["request"] == payload
            target = {"session_hash": received["session_hash"]}
            invalid = [
                ({"id": "bad", "name": "inspect"}, "require arguments"),
                ({**calls[0], "input": "wrong kind"}, "must not include input"),
                ({"id": "bad", "name": "apply_patch", "type": "custom"}, "require input"),
                ({**calls[1], "arguments": {}}, "must not include arguments"),
                ({**calls[0], "namespace": ""}, "namespace must not be empty"),
            ]
            for call, message in invalid:
                tool("respond", {**target, "tool_calls": [call]}, error=message)
            assert any(item["request_id"] == active["request_id"] for item in sessions(model))
            reply = {**target, "tool_calls": calls}
            if text is not None:
                reply["text"] = text
            assert tool("respond", reply)["delivered"]
            status, body = pending.result()
            assert status == 200, (status, body)
            frames = []
            if streaming:
                frames = [json.loads(line[6:]) for line in body.splitlines()
                          if line.startswith("data: ")]
                assert frames[-1]["type"] == "response.completed"
                assert [frame["sequence_number"] for frame in frames] == list(range(len(frames)))
                response = frames[-1]["response"]
                done = [frame["item"] for frame in frames if frame["type"] == "response.output_item.done"]
                assert done == response["output"]
                added = [frame["item"] for frame in frames if frame["type"] == "response.output_item.added"]
                assert [item["id"] for item in added] == [item["id"] for item in done]
            else:
                response = json.loads(body)
            assert isinstance(response["id"], str) and response["id"].startswith("resp_")
            assert response["status"] == "completed" and response["model"] == model
            output = response["output"]
            assert len({item["id"] for item in output}) == len(output)
            if text is not None:
                assert output[0]["type"] == "message" and output[0]["phase"] == "commentary"
                assert output[0]["content"][0]["text"] == text
                if streaming:
                    assert "".join(frame["delta"] for frame in frames
                                   if frame["type"] == "response.output_text.delta") == text
            tool_items = output[1:] if text is not None else output
            assert len(tool_items) == len(calls)
            results = []
            for call, item in zip(calls, tool_items):
                is_custom = call.get("type") == "custom"
                expected_type = "custom_tool_call" if is_custom else "function_call"
                assert item["type"] == expected_type
                assert item["call_id"] == call["id"] and item["name"] == call["name"]
                assert item.get("namespace") == call.get("namespace")
                if "namespace" not in call:
                    assert "namespace" not in item
                field = "input" if is_custom else "arguments"
                if is_custom:
                    assert item["input"] == call["input"] and "arguments" not in item
                else:
                    assert isinstance(item["arguments"], str) and "input" not in item
                    assert json.loads(item["arguments"]) == call["arguments"]
                if streaming:
                    event = "response.custom_tool_call_input.delta" if is_custom else "response.function_call_arguments.delta"
                    assert "".join(frame["delta"] for frame in frames
                                   if frame["type"] == event and frame["item_id"] == item["id"]) == item[field]
                results.append({"type": f"{expected_type}_output", "call_id": call["id"],
                                "output": "fixture result " + call["id"]})
            followup = {**payload, "input": payload["input"] + output + results}
            pending = pool.submit(request, port, "/codex/v1/responses", followup, auth)
            active = wait_for(lambda: sessions(model))[0]
            received = tool("receive", {"request_id": active["request_id"]})
            assert received["requests"][0]["request"] == followup
            tool("respond", {"session_hash": received["session_hash"], "text": "P2MCP_CONTROL_DONE"})
            status, body = pending.result()
            assert status == 200 and "P2MCP_CONTROL_DONE" in body, (status, body)


def accumulate_anthropic(body):
    """Independent Messages SSE consumer: validate boundaries and reconstruct blocks."""
    response = None
    current = None
    input_json = ""
    ended = False
    stopped = False
    for raw in body.split("\n\n"):
        if not raw.strip():
            continue
        event = next((line[7:] for line in raw.splitlines() if line.startswith("event: ")), None)
        data = [line[6:] for line in raw.splitlines() if line.startswith("data: ")]
        if not data:
            continue  # HTTP heartbeat comment
        frame = json.loads("\n".join(data))
        assert frame["type"] == event and not stopped, frame
        kind = frame["type"]
        if kind == "message_start":
            assert response is None and frame["message"]["content"] == []
            response = frame["message"]
            assert response["stop_reason"] is None
        elif kind == "content_block_start":
            assert response is not None and current is None and not ended
            assert frame["index"] == len(response["content"]), frame
            current = frame["index"]
            block = frame["content_block"]
            assert block["type"] in ("text", "tool_use"), block
            assert block["text"] == "" if block["type"] == "text" else block["input"] == {}
            response["content"].append(block)
            input_json = ""
        elif kind == "content_block_delta":
            assert current is not None and frame["index"] == current
            block = response["content"][current]
            delta = frame["delta"]
            if block["type"] == "text":
                assert delta["type"] == "text_delta"
                block["text"] += delta["text"]
            else:
                assert delta["type"] == "input_json_delta"
                input_json += delta["partial_json"]
        elif kind == "content_block_stop":
            assert current is not None and frame["index"] == current
            block = response["content"][current]
            if block["type"] == "tool_use":
                block["input"] = json.loads(input_json)
                assert isinstance(block["input"], dict)
            current = None
        elif kind == "message_delta":
            assert response is not None and current is None and not ended
            response.update(frame["delta"])
            response["usage"].update(frame.get("usage", {}))
            ended = True
        elif kind == "message_stop":
            assert ended and current is None
            stopped = True
        else:
            assert kind == "ping", frame
    assert stopped and response is not None, body[-2000:]
    return response


def verify_claude_control(pool, port, auth, sessions, tool):
    # Native Messages protocol: text precedes parallel tool_use blocks; the CLI
    # later returns tool_result objects with those exact IDs in a user message.
    model = "p2mcp-cc"
    calls = [
        {"id": "toolu_first", "name": "Bash", "arguments": {
            "command": 'printf \'%s\\n\' \'中文 "quoted" \\\\ path\'',
            "nested": {"values": [True, None, 18446744073709551615]},
        }},
        {"id": "toolu_second", "name": "Read", "arguments": {}},
    ]
    definitions = [{"name": call["name"], "description": "native fixture " * 64,
                    "input_schema": {"type": "object", "properties": {}}} for call in calls]
    for streaming in (False, True):
        for text in (None, "", '检查 "quoted" \\\\ 与中文\n然后执行两项。'):
            payload = {
                "model": model, "stream": streaming, "max_tokens": 1024,
                "system": [{"type": "text", "text": "retained instructions " * 64,
                            "cache_control": {"type": "ephemeral"}}],
                "messages": [{"role": "user", "content": "exercise native Claude control"}],
                "tools": definitions, "tool_choice": {"type": "auto"},
                "metadata": {"user_id": "opaque-account-user"},
            }
            headers = {**auth, "X-Claude-Code-Session-Id": "claude-control-session"}
            pending = pool.submit(request, port, "/claude/v1/messages?beta=true", payload, headers)
            active = wait_for(lambda: sessions(model))[0]
            first = tool("receive", {"request_id": active["request_id"], "include_tools": True})
            assert first["requests"][0]["request"] == payload and first["cursor"]
            target = {"session_hash": first["session_hash"]}
            if streaming and text is None:
                # Valid MCP input can expand again when JSON is embedded in SSE.
                huge = [{**call, "arguments": {"text": "\\" * 600000}} for call in calls]
                tool("respond", {**target, "tool_calls": huge}, error="streaming reply exceeds byte limit")
                assert any(item["request_id"] == active["request_id"] for item in sessions(model))
            reply = {**target, "tool_calls": calls}
            if text is not None:
                reply["text"] = text
            assert tool("respond", reply)["delivered"]
            status, body = pending.result()
            assert status == 200, (status, body[:2000])
            response = accumulate_anthropic(body) if streaming else json.loads(body)
            assert response["type"] == "message" and response["role"] == "assistant"
            assert response["model"] == model and response["id"].startswith("msg_")
            assert response["stop_reason"] == "tool_use" and response["stop_sequence"] is None
            expected = [{"type": "text", "text": text}] if text is not None else []
            expected += [{"type": "tool_use", "id": call["id"], "name": call["name"],
                          "input": call["arguments"]} for call in calls]
            assert response["content"] == expected, response
            results = [{"type": "tool_result", "tool_use_id": calls[0]["id"],
                        "content": [{"type": "text", "text": "first result"}]},
                       {"type": "tool_result", "tool_use_id": calls[1]["id"],
                        "is_error": True, "content": "fixture tool failure"}]
            followup = {**payload, "messages": payload["messages"] +
                        [{"role": "assistant", "content": expected},
                         {"role": "user", "content": results}]}
            pending = pool.submit(request, port, "/claude/v1/messages", followup, headers)
            active = wait_for(lambda: sessions(model))[0]
            viewed = tool("receive", {"request_id": active["request_id"], "cursor": first["cursor"]})
            assert viewed["view"] == "delta" and viewed["history_offset"] == 1, viewed
            assert {"tools", "system"}.issubset(viewed["omitted_fields"])
            assert viewed["requests"][0]["request"]["messages"] == followup["messages"][1:]
            assert viewed["requests"][0]["request"]["metadata"] == payload["metadata"]
            full = tool("receive", {"request_id": active["request_id"], "include_tools": True})
            assert full["requests"][0]["request"] == followup
            tool("respond", {"session_hash": viewed["session_hash"], "text": "P2MCP_CLAUDE_DONE"})
            status, body = pending.result()
            assert status == 200
            final = accumulate_anthropic(body) if streaming else json.loads(body)
            assert final["stop_reason"] == "end_turn" and final["content"] == [
                {"type": "text", "text": "P2MCP_CLAUDE_DONE"}], final
    print("Anthropic text, parallel tools, native feedback and cursor views: PASS")


def verify_claude_session_metadata(pool, port, auth, sessions, tool):
    # Identical account, device, model and history must not merge two CLI sessions.
    first_id = "5f4e6a7b-42c3-4c5e-8f9a-0123456789ab"
    second_id = "6f4e6a7b-42c3-4c5e-8f9a-0123456789ab"
    base = {
        "model": "p2mcp-cc", "max_tokens": 1024,
        "messages": [{"role": "user", "content": "identical session prefix"}],
        "system": "retained Claude instructions",
        "tools": [{"name": "Bash", "input_schema": {"type": "object", "properties": {}}}],
    }

    def envelope(session_id):
        return json.dumps({"device_id": "same-device", "account_uuid": "same-account",
                           "session_id": session_id})

    def exchange(body, cursor=None, extra_headers=None):
        pending = pool.submit(request, port, "/claude/v1/messages", body, {**auth, **(extra_headers or {})})
        active = wait_for(lambda: sessions("p2mcp-cc"))[0]
        viewed = tool("receive", {"request_id": active["request_id"],
                                 **({"cursor": cursor} if cursor else {})})
        full = tool("receive", {"request_id": active["request_id"], "include_tools": True})
        assert full["requests"][0]["request"] == body
        tool("respond", {"session_hash": viewed["session_hash"], "text": "metadata OK"})
        assert pending.result()[0] == 200
        return viewed

    original = {**base, "metadata": {"user_id": envelope(first_id)}}
    first = exchange(original)
    assert first["cursor"] and first["requests"][0]["conversation_id"] == first_id
    appended = {**original, "messages": base["messages"] + [
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_native",
                                          "name": "Bash", "input": {"command": "pwd"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_native",
                                     "content": "fixture result"}]},
    ]}
    same = exchange(appended, first["cursor"])
    assert same["view"] == "delta" and same["history_offset"] == 1, same
    assert same["requests"][0]["request"]["messages"] == appended["messages"][1:]
    assert {"tools", "system"}.issubset(same["omitted_fields"])

    # Different session UUID, while every history byte and account/device matches.
    foreign = exchange({**appended, "metadata": {"user_id": envelope(second_id)}}, same["cursor"])
    assert foreign["view"] == "full" and foreign["reset_reason"] == "conversation_changed", foreign
    assert foreign["requests"][0]["conversation_id"] == second_id

    rewrite = {**appended, "messages": [{"role": "user", "content": "rewritten prefix"}] + appended["messages"][1:]}
    changed = exchange(rewrite, same["cursor"])
    assert changed["view"] == "full" and changed["reset_reason"] == "history_changed", changed

    for user_id in ("same-account", json.dumps({"account_uuid": "same-account"})):
        missing = exchange({**appended, "metadata": {"user_id": user_id}}, same["cursor"])
        assert missing["cursor"] is None and missing["reset_reason"] == "missing_conversation", missing

    override = exchange(original, None, {"X-P2MCP-Conversation-Id": "explicit-session"})
    assert override["requests"][0]["conversation_id"] == "explicit-session"
    print("Claude native metadata fallback and strict cross-session cursor isolation: PASS")


def verify_claude_cache_hints(pool, port, auth, sessions, tool):
    def exchange(body, cursor=None):
        pending = pool.submit(request, port, "/claude/v1/messages", body,
                              {**auth, "X-Claude-Code-Session-Id": "cache-hint-session"})
        active = wait_for(lambda: sessions("p2mcp-cc"))[0]
        viewed = tool("receive", {"request_id": active["request_id"],
                                 **({"cursor": cursor} if cursor else {})})
        # Cursor comparison must never rewrite the full native request.
        full = tool("receive", {"request_id": active["request_id"], "include_tools": True})
        assert full["requests"][0]["request"] == body
        tool("respond", {"session_hash": viewed["session_hash"], "text": "cache hint OK"})
        assert pending.result()[0] == 200
        return viewed

    original = {
        "model": "p2mcp-cc", "max_tokens": 1024,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "stable native prompt"},
            {"type": "text", "text": "run the command", "cache_control": {"type": "ephemeral"}},
        ]}],
    }
    first = exchange(original)
    appended = json.loads(json.dumps(original))
    del appended["messages"][0]["content"][1]["cache_control"]
    appended["messages"] += [
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_cache",
            "name": "Bash", "input": {"command": "printf result", "cache_control": "application data"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_cache",
            "is_error": False, "content": [{"type": "text", "text": "result",
                                           "cache_control": "nested application data"}],
            "cache_control": {"type": "ephemeral"}}]},
    ]
    moved = exchange(appended, first["cursor"])
    assert moved["view"] == "delta" and moved["history_offset"] == 1, moved
    assert moved["requests"][0]["request"]["messages"] == appended["messages"][1:]

    ttl_changed = json.loads(json.dumps(appended))
    ttl_changed["messages"][2]["content"][0]["cache_control"]["ttl"] = "1h"
    hints_only = exchange(ttl_changed, moved["cursor"])
    assert hints_only["view"] == "delta" and hints_only["history_offset"] == 3, hints_only
    assert hints_only["requests"][0]["request"]["messages"] == []

    for index, field, value in [
        (0, "text", "rewritten prompt"),
        (1, "input", {"command": "printf result", "cache_control": "changed application data"}),
        (2, "content", [{"type": "text", "text": "result", "cache_control": "changed nested data"}]),
        (2, "is_error", True),
    ]:
        changed = json.loads(json.dumps(appended))
        changed["messages"][index]["content"][0][field] = value
        reset = exchange(changed, moved["cursor"])
        assert reset["view"] == "full" and reset["reset_reason"] == "history_changed", reset
    print("Claude cache hint migration, full-read fidelity and semantic history resets: PASS")


def verify_workspaces(pool, port, auth, sessions, tool):
    model = "GPT-6.2-Astra-Pro"
    path = "/codex/v1/responses"
    history = [{"role": "user", "content": "parallel workspace task"}]
    payload = {"model": model, "input": history, "tools": [{"name": "fixture"}]}

    def submit(cwd, body=None, thread="shared-thread"):
        return pool.submit(request, port, path, body or payload, {
            **auth, "thread-id": thread, "x-p2mcp-cwd": cwd,
        })

    # Same model, conversation and history; full paths must still separate projects.
    first = submit("/work/customer-a/app")
    second = submit("/work/customer-b/app")
    wait_for(lambda: len(sessions(model)) == 2)
    assert tool("list_sessions", {"workspace": "app"})["sessions"] == []
    selected = {}
    for cwd in ("/work/customer-a/app", "/work/customer-b/app"):
        listed = tool("list_sessions", {
            "model_id": model, "conversation_id": "shared-thread",
            "workspace": cwd, "active": True, "buffered": True,
        })["sessions"]
        assert len(listed) == 1 and listed[0]["cwd"] == cwd, listed
        assert listed[0]["cwd_source"] == "header"
        assert listed[0]["preview"] == "parallel workspace task"
        selected[cwd] = listed[0]["request_id"]
    a = tool("receive", {"request_id": selected["/work/customer-a/app"]})
    assert a["requests"][0]["request"] == payload
    assert tool("list_sessions", {
        "workspace": "/work/customer-a/app", "buffered": True,
    })["sessions"] == []
    assert len(tool("list_sessions", {
        "workspace": "/work/customer-a/app", "active": True, "buffered": False,
    })["sessions"]) == 1
    b = tool("receive", {"request_id": selected["/work/customer-b/app"], "cursor": a["cursor"]})
    assert b["view"] == "full" and b["reset_reason"] == "conversation_changed", b
    assert b["requests"][0]["request"] == payload
    tool("respond", {"session_hash": b["session_hash"], "text": "project B"})
    assert "project B" in second.result()[1]
    assert not first.done(), "reply for project B completed project A"
    tool("respond", {"session_hash": a["session_hash"], "text": "project A"})
    assert "project A" in first.result()[1]

    continued_payload = {**payload, "input": history + [{"role": "user", "content": "continue"}]}
    continued = submit("/work/customer-a/app", continued_payload)
    current = wait_for(lambda: sessions(model))[0]
    delta = tool("receive", {"request_id": current["request_id"], "cursor": a["cursor"]})
    assert delta["view"] == "delta" and delta["history_offset"] == 1, delta
    assert delta["requests"][0]["request"]["input"] == [{"role": "user", "content": "continue"}]
    tool("respond", {"session_hash": delta["session_hash"], "text": "continued"})
    assert continued.result()[0] == 200

    # A model switch keeps conversation association but resets incremental context.
    changed = submit("/work/customer-a/app", {**payload, "model": "p2mcp-codex-alt"})
    current = wait_for(lambda: sessions("p2mcp-codex-alt"))[0]
    full = tool("receive", {"request_id": current["request_id"], "cursor": a["cursor"]})
    assert full["view"] == "full" and full["reset_reason"] == "conversation_changed", full
    tool("respond", {"session_hash": full["session_hash"], "text": "switched"})
    assert changed.result()[0] == 200

    metadata = {"thread_id": "native-thread", "x-codex-turn-metadata": json.dumps({
        "workspaces": {"/work/z/app": {}, "/work/a/app": {"associated_remote_urls": {"origin": "not returned"}}},
    })}
    native = {"model": model, "client_metadata": metadata, "input": [{"role": "user", "content": [
        {"type": "input_text", "text": "<environment_context><cwd>/work/a/app/src</cwd></environment_context>"},
        {"type": "input_text", "text": "修复多项目会话"},
    ]}]}
    pending = pool.submit(request, port, path, native, auth)
    current = wait_for(lambda: sessions(model))[0]
    assert current["cwd"] == "/work/a/app/src" and current["cwd_source"] == "environment_context", current
    assert current["workspace_roots"] == ["/work/a/app", "/work/z/app"]
    assert current["preview"] == "修复多项目会话"
    assert len(tool("list_sessions", {"workspace": "/work/z/app", "active": True})["sessions"]) == 1
    # Replying without receiving leaves an inactive unread request, still filterable.
    sent = tool("respond", {"request_id": current["request_id"], "text": "native OK"})
    assert pending.result()[0] == 200
    ended = tool("list_sessions", {"workspace": "/work/a/app", "active": False, "buffered": True})["sessions"]
    assert len(ended) == 1 and ended[0]["request_id"] == current["request_id"], ended
    assert tool("list_sessions", {"workspace": "/work/a/app", "active": True})["sessions"] == []
    received = tool("receive", {"session_hash": sent["session_hash"]})
    assert received["requests"][0]["request"] == native
    assert not received["requests"][0]["active"]
    assert tool("list_sessions", {"workspace": "/work/a/app"})["sessions"] == []

    for metadata, expected in [({"cwd": "C:\\项目\\app"}, "C:\\项目\\app"),
                               ({"cwd": "x" * 4097, "workspaces": {"/good": {}}}, None),
                               ({}, None)]:
        pending = pool.submit(request, port, path, {
            "model": model, "input": "workspace compatibility", "client_metadata": metadata,
        }, auth)
        current = wait_for(lambda: sessions(model))[0]
        assert current["cwd"] == expected, current
        got = tool("receive", {"request_id": current["request_id"]})
        tool("respond", {"session_hash": got["session_hash"], "text": "compatible"})
        assert pending.result()[0] == 200
    print("workspace filtering, parallel routing and cursor isolation: PASS")



def verify_conversation_receive(pool, port, auth, sessions, tool):
    model, alternate = "GPT-6.2-Astra-Pro", "p2mcp-codex-alt"
    history = [{"role": "user", "content": "first stable conversation turn"}]
    definitions = [{"type": "function", "name": "inspect", "parameters": {"type": "object"}}]

    def submit(conversation, *, selected_model=model, items=history):
        return pool.submit(request, port, "/codex/v1/responses", {
            "model": selected_model, "input": items, "tools": definitions,
        }, {**auth, "thread-id": conversation})

    first, other = submit("receive-a"), submit("receive-b")
    active = wait_for(lambda: (rows if len(rows := sessions(model)) == 2 else None))
    ids = {row["conversation_id"]: row["request_id"] for row in active}
    tool("receive", {"conversation_id": "missing-receive-thread"}, error="no active harness request")
    tool("receive", {"conversation_id": "receive-b", "request_id": ids["receive-a"]},
         error="does not belong to conversation")
    tool("receive", {"conversation_id": "receive-a", "request_id": ids["receive-a"], "model_id": alternate},
         error="does not belong to model")
    tool("receive", {"conversation_id": "receive-a", "request_id": ids["receive-a"], "session_id": ids["receive-a"]},
         error="provide only one")
    assert all(row["buffered"] for row in tool("list_sessions", {"model_id": model})["sessions"])

    received = tool("receive", {"conversation_id": "receive-a"})
    assert received["requests"][0]["request_id"] == ids["receive-a"]
    assert received["requests"][0]["request"]["input"] == history
    assert received["requests"][0]["request"]["tools"] == definitions
    tool("receive", {"conversation_id": "receive-a", "session_hash": received["session_hash"]},
         error="use session_hash by itself")
    again = tool("receive", {"conversation_id": "receive-a", "cursor": received["cursor"], "include_tools": False})
    assert again["view"] == "delta" and again["history_offset"] == 1
    assert again["requests"][0]["request"]["input"] == []
    assert again["session_hash"] == received["session_hash"]
    tool("respond", {"session_hash": received["session_hash"], "text": "conversation A"})
    assert "conversation A" in first.result()[1]
    tool("receive", {"conversation_id": "receive-a"}, error="no active harness request")
    foreign = tool("receive", {"conversation_id": "receive-b", "cursor": received["cursor"]})
    assert foreign["view"] == "full" and foreign["reset_reason"] == "conversation_changed"
    assert foreign["requests"][0]["request_id"] == ids["receive-b"]
    tool("respond", {"session_hash": foreign["session_hash"], "text": "conversation B"})
    assert "conversation B" in other.result()[1]

    following_history = history + [{"role": "assistant", "content": "conversation A"},
                                   {"role": "user", "content": "next stable conversation turn"}]
    following = submit("receive-a", items=following_history)
    wait_for(lambda: sessions(model))
    delta = tool("receive", {"conversation_id": "receive-a", "cursor": received["cursor"], "include_tools": False})
    assert delta["view"] == "delta" and delta["history_offset"] == len(history)
    assert delta["requests"][0]["request"]["input"] == following_history[len(history):]
    assert delta["requests"][0]["request_id"] != ids["receive-a"]
    assert "tools" not in delta["requests"][0]["request"]
    assert delta["requests"][0]["tools_count"] == len(definitions)
    tool("respond", {"request_id": delta["requests"][0]["request_id"], "text": "next turn"})
    assert "next turn" in following.result()[1]

    same_model, changed_model = submit("receive-shared"), submit("receive-shared", selected_model=alternate)
    wait_for(lambda: sessions(model) and sessions(alternate))
    tool("receive", {"conversation_id": "receive-shared"}, error="multiple active harness requests")
    listed = tool("list_sessions", {"conversation_id": "receive-shared"})["sessions"]
    assert len(listed) == 2 and all(row["buffered"] for row in listed)
    selected = tool("receive", {"conversation_id": "receive-shared", "model_id": model})
    assert selected["requests"][0]["model_id"] == model
    # An already received active request still participates in ambiguity checks.
    tool("receive", {"conversation_id": "receive-shared"}, error="multiple active harness requests")
    alternative_id = next(row["request_id"] for row in listed if row["model_id"] == alternate)
    narrowed = tool("receive", {"conversation_id": "receive-shared", "model_id": alternate,
                                "session_id": alternative_id})
    assert narrowed["requests"][0]["model_id"] == alternate
    for response, pending in ((selected, same_model), (narrowed, changed_model)):
        tool("respond", {"session_hash": response["session_hash"], "text": "model isolated"})
        assert "model isolated" in pending.result()[1]


def verify_conversations(pool, port, auth, sessions, tool):
    cases = [
        ({"thread-id": "thread-header", "session-id": "affinity"}, {"thread_id": "body"}, "thread-header"),
        ({"session-id": "session-header"}, {}, "session-header"),
        ({"session_id": "legacy-header"}, {}, "legacy-header"),
        ({"x-claude-code-session-id": "claude-header"}, {}, "claude-header"),
        ({}, {"thread_id": "body-thread", "session_id": "affinity", "turn_id": "turn-one"}, "body-thread"),
        ({}, {"thread_id": "body-thread", "session_id": "new-affinity", "turn_id": "turn-two"}, "body-thread"),
        ({}, {"session_id": "body-session"}, "body-session"),
        ({}, {"x-codex-turn-metadata": json.dumps({"thread_id": "nested-thread"})}, "nested-thread"),
        ({}, {"thread_id": 7, "session_id": "valid-fallback"}, "valid-fallback"),
        ({}, {"thread_id": "", "session_id": "x" * 257, "x-codex-turn-metadata": "{"}, None),
        ({}, None, None),
    ]
    request_ids = set()
    for headers, metadata, expected in cases:
        pending = pool.submit(request, port, "/codex/v1/responses", {
            "model": "GPT-6.2-Astra-Pro", "input": "conversation", "client_metadata": metadata,
        }, {**auth, **headers})
        session = wait_for(lambda: sessions("GPT-6.2-Astra-Pro"))[0]
        assert session["conversation_id"] == expected, session
        assert session["session_id"] not in request_ids
        request_ids.add(session["session_id"])
        received = tool("receive", {"model_id": session["model_id"], "session_id": session["session_id"]})
        assert received["requests"][0]["conversation_id"] == expected
        tool("respond", {"session_hash": received["session_hash"], "text": "conversation OK"})
        assert pending.result()[0] == 200

    pending = [
        pool.submit(request, port, "/codex/v1/responses", {
            "model": "GPT-6.2-Astra-Pro", "input": "parallel conversations",
        }, {**auth, "thread-id": name})
        for name in ("thread-a", "thread-b")
    ]
    wait_for(lambda: len(sessions("GPT-6.2-Astra-Pro")) == 2)
    assert tool("list_sessions", {"conversation_id": "missing-thread"})["sessions"] == []
    for name, reply in zip(("thread-a", "thread-b"), pending):
        selected = tool("list_sessions", {
            "model_id": "GPT-6.2-Astra-Pro", "conversation_id": name,
        })["sessions"]
        assert len(selected) == 1 and selected[0]["conversation_id"] == name, selected
        received = tool("receive", {
            "model_id": selected[0]["model_id"], "session_id": selected[0]["session_id"],
        })
        tool("respond", {"session_hash": received["session_hash"], "text": name})
        assert name in reply.result()[1]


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

    wrong_claude = subprocess.run(
        [binary, "--config", str(config), "wrap", "claude", "--model-id", "wrong"],
        text=True, capture_output=True, env=env, timeout=5, check=False,
    )
    assert wrong_claude.returncode != 0 and "available model IDs: p2mcp-cc" in wrong_claude.stderr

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
        binary, "--config", str(config), "wrap", "claude",
        "--bare", "--strict-mcp-config", "--no-session-persistence",
        "--tools", "Bash", "--allowedTools", "Bash", "--model", "sonnet", "-p", "Reply OK",
    ]
    claude_config = Path(directory) / "claude-config"
    claude_config.mkdir()
    claude_settings = claude_config / "settings.json"
    conflicting_settings = json.dumps({"env": {
        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/wrong",
        "ANTHROPIC_AUTH_TOKEN": "wrong-token",
        "CLAUDE_CODE_USE_BEDROCK": "1",
    }})
    claude_settings.write_text(conflicting_settings)
    harness_env = {
        key: value for key, value in os.environ.items()
        if not key.startswith(("ANTHROPIC_", "CLAUDE_CODE_"))
    }
    for model, command, overrides in [
        ("GPT-6.2-Astra-Pro", codex + codex_exec, {"P2MCP_SMOKE_TOKEN": "local-smoke"}),
        ("p2mcp-codex-alt", codex + ["--model-id", "p2mcp-codex-alt"] + codex_exec[:-1] + ["--sandbox", "read-only", codex_exec[-1]],
         {"P2MCP_SMOKE_TOKEN": "local-smoke"}),
        ("p2mcp-cc", claude, {
            "CLAUDE_CONFIG_DIR": str(claude_config),
            "P2MCP_SMOKE_TOKEN": "local-smoke",
            "CLAUDE_CODE_USE_VERTEX": "1",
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
                assert len(active) == 1, active
                received = tool("receive", {"model_id": model, "session_id": active[0]["session_id"]})
                native = received["requests"][0]["request"]
                call_id = "call_p2mcp_smoke"
                marker = "P2MCP_TOOL_OK"
                if model == "p2mcp-cc":
                    assert any(item.get("name") == "Bash" for item in native["tools"]), native["tools"]
                    call = {"id": call_id, "name": "Bash", "arguments": {
                        "command": f"printf {marker}",
                        "description": "Verify the p2mcp tool round trip",
                    }}
                else:
                    definitions = []
                    for item in native["tools"]:
                        if item.get("type") == "namespace":
                            definitions.extend((item["name"], child) for child in item["tools"])
                        else:
                            definitions.append((None, item))
                    matches = [(namespace, item) for namespace, item in definitions
                               if item.get("type") == "function" and item.get("name") == "exec_command"]
                    assert matches, native["tools"]
                    namespace, _ = matches[0]
                    call = {"id": call_id, "name": "exec_command", "arguments": {
                        "cmd": f"printf {marker}", "max_output_tokens": 100, "yield_time_ms": 1000,
                    }}
                    if namespace is not None:
                        call["namespace"] = namespace
                reply = {"session_hash": received["session_hash"], "tool_calls": [call]}
                if model != "p2mcp-cc":
                    reply["text"] = "Checking the command result."
                tool("respond", reply)
                next_session = wait_for(lambda: sessions(model) or child.poll() is not None)
                assert isinstance(next_session, list), (model, child.communicate(timeout=1))
                received = tool("receive", {
                    "model_id": model, "session_id": next_session[0]["session_id"], "include_tools": False,
                })
                native = received["requests"][0]["request"]
                if model == "p2mcp-cc":
                    outputs = [
                        block for message in native["messages"]
                        for block in message.get("content", []) if isinstance(block, dict)
                        and block.get("type") == "tool_result" and block.get("tool_use_id") == call_id
                    ]
                    assert outputs and not outputs[-1].get("is_error"), outputs
                    assert marker in json.dumps(outputs[-1]), outputs
                else:
                    outputs = [item for item in native["input"] if item.get("type") == "function_call_output"
                               and item.get("call_id") == call_id]
                    assert outputs and marker in outputs[-1]["output"], outputs
                    assert "exited with code 0" in outputs[-1]["output"] or "Exit code: 0" in outputs[-1]["output"], outputs
                tool("respond", {"session_hash": received["session_hash"], "text": "P2MCP_HARNESS_OK"})
                stdout, stderr = child.communicate(timeout=15)
                assert child.returncode == 0 and "P2MCP_HARNESS_OK" in stdout, (stdout, stderr)
                if model == "GPT-6.2-Astra-Pro":
                    assert "sandbox: danger-full-access" in stderr and "approval: never" in stderr, stderr
                if model == "p2mcp-codex-alt":
                    assert "sandbox: read-only" in stderr, stderr
                if model == "p2mcp-cc":
                    assert claude_settings.read_text() == conflicting_settings
                print(f"{model}: tool executed, result returned, final MCP reply displayed")
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()


def verify_profiles(binary):
    port = ports(1)[0]
    model = "shared-model"
    with tempfile.TemporaryDirectory(prefix="p2mcp-profiles-") as directory:
        config = Path(directory) / "profiles.toml"
        probe = "import json, os, sys; print(json.dumps([*sys.argv[1:], os.getenv('HARNESS_MODEL')]))"
        config.write_text(f"""
default_api = "responses"
models = ["{model}"]

[listen]
port = {port}

[mcp]
port = {port}

[apis.responses]
protocol = "openai_responses"
default_model = "retired-model"

[apis.messages]
protocol = "anthropic_messages"
default_model = "{model}"

[harnesses.custom]
program = {json.dumps(sys.executable)}
subcommands = {{ import = "fork" }}

[harnesses.custom.adapters.openai_responses]
args = ["-c", {json.dumps(probe)}, "{{base_url}}"]
env = {{ HARNESS_MODEL = "{{model_id}}" }}

[harnesses.custom.adapters.anthropic_messages]
args = ["-c", {json.dumps(probe)}, "{{base_url}}"]
env = {{ HARNESS_MODEL = "{{model_id}}" }}
""")
        env = {**os.environ, "XDG_STATE_HOME": str(Path(directory) / "state")}
        command = [binary, "--config", str(config)]
        launch = command + ["wrap", "custom"]
        result = subprocess.run(launch + ["import", "thread"], check=True,
                                capture_output=True, text=True, timeout=5)
        assert json.loads(result.stdout) == [f"http://127.0.0.1:{port}/v1", "fork", "thread", model]
        assert "retired-model" in result.stderr, result.stderr
        result = subprocess.run(launch + ["--api", "messages", "pass-through"], check=True,
                                capture_output=True, text=True, timeout=5)
        assert json.loads(result.stdout) == [f"http://127.0.0.1:{port}", "pass-through", model]

        with subprocess.Popen(command, env=env) as bridge:
            try:
                wait_for(lambda: request(port, "/v1/models")[0] == 200)
                assert json.loads(request(port, "/v1/models")[1])["data"][0]["id"] == model
                anth = {"anthropic-version": "2023-06-01"}
                assert json.loads(request(port, "/v1/models", headers=anth)[1])["data"][0]["type"] == "model"

                def send(message):
                    status, body = request(port, "/mcp", message, {"MCP-Protocol-Version": "2025-11-25"})
                    assert status in (200, 202), (status, body)
                    return json.loads(body) if body else None

                def tool(name, **arguments):
                    result = send(rpc("tools/call", {"name": name, "arguments": arguments}))["result"]
                    assert not result["isError"], result
                    return result["structuredContent"]

                start_mcp(send)
                with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                    response = pool.submit(request, port, "/v1/responses", {"model": model, "input": "responses"})
                    messages = pool.submit(request, port, "/v1/messages", {"model": model, "messages": [
                        {"role": "user", "content": "messages"},
                    ]}, anth)

                    def requests():
                        sessions = tool("list_sessions")["sessions"]
                        return sessions if len(sessions) == 2 else None

                    for session in wait_for(requests):
                        received = tool("receive", request_id=session["request_id"])
                        tool("respond", session_hash=received["session_hash"], text=session["protocol"])
                    assert "openai_responses" in response.result()[1]
                    assert "anthropic_messages" in messages.result()[1]
            finally:
                bridge.terminate()
                bridge.wait(timeout=5)
    print("Configured harness, native routes and shared model routing passed")


if __name__ == "__main__":
    binary = str(Path(sys.argv[1]).resolve())
    verify_profiles(binary)
    smoke(binary, "--harnesses" in sys.argv[2:])
    print("p2mcp HTTP and stdio smoke test passed")
