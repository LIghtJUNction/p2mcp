#!/usr/bin/env python3
"""Exercise native Gemini requests, replies, and tools over the real bridge."""
import concurrent.futures
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from smoke import ports, request, rpc, start_mcp, wait_for


def frames(body):
    assert not any(line.startswith(":") for line in body.splitlines()), (
        "Gemini CLI 0.71.1 uses a Google SDK parser that rejects SSE comments"
    )
    return [json.loads(line[6:]) for line in body.splitlines() if line.startswith("data: ")]


def gemini(binary):
    port = ports(1)[0]
    model = "p2mcp-gemini"
    token = "local-gemini-test"
    with tempfile.TemporaryDirectory(prefix="p2mcp-gemini-") as directory:
        root = Path(directory)
        config = root / "p2mcp.toml"
        config.write_text(f"""
response_timeout_secs = 2
default_api = "gemini"
models = ["{model}"]
[listen]
host = "127.0.0.1"
port = {port}
token_env = "P2MCP_GEMINI_TEST_TOKEN"
[mcp]
host = "127.0.0.1"
port = {port}
token_env = "P2MCP_GEMINI_TEST_TOKEN"
[apis.gemini]
protocol = "gemini_generate_content"
default_model = "{model}"
""".lstrip())
        env = {
            **os.environ,
            "P2MCP_GEMINI_TEST_TOKEN": token,
            "XDG_STATE_HOME": str(root / "state"),
        }
        with subprocess.Popen(
            [binary, "--config", str(config)],
            env=env,
            stdout=subprocess.DEVNULL,
        ) as bridge:
            try:
                auth = {"x-goog-api-key": token}
                mcp_auth = {
                    "Authorization": f"Bearer {token}",
                    "MCP-Protocol-Version": "2025-11-25",
                }

                def http(message):
                    status, body = request(port, "/mcp", message, mcp_auth)
                    assert status in (200, 202), (status, body)
                    return json.loads(body) if body else None

                def tool(name, args=None, error=None):
                    response = http(rpc("tools/call", {
                        "name": name, "arguments": args or {},
                    }))["result"]
                    if error:
                        assert response.get("isError"), response
                        assert error in response["content"][0]["text"], response
                        return None
                    assert not response.get("isError"), response
                    return response["structuredContent"]

                def active():
                    return [
                        item for item in tool("list_sessions", {"model_id": model})["sessions"]
                        if item["active"]
                    ]

                wait_for(lambda: request(port, "/v1beta/models")[0] == 401)
                start_mcp(http)
                status, body = request(port, "/v1beta/models", headers=auth)
                assert status == 200, (status, body)
                models = json.loads(body)["models"]
                assert len(models) == 1 and models[0]["name"] == f"models/{model}", models
                assert "generateContent" in models[0]["supportedGenerationMethods"]
                assert "countTokens" not in models[0]["supportedGenerationMethods"]
                status, body = request(port, f"/v1beta/models/{model}", headers=auth)
                assert status == 200 and json.loads(body) == models[0], (status, body)
                status, body = request(port, "/v1beta/models/missing:generateContent", {}, auth)
                assert status == 404 and json.loads(body)["error"]["status"] == "NOT_FOUND"
                assert request(port, f"/v1beta/models/{model}:generateContent", {})[0] == 401
                status, body = request(port, f"/v1beta/models/{model}:countTokens", {}, auth)
                assert status == 501 and json.loads(body)["error"]["status"] == "UNIMPLEMENTED"
                status, body = request(
                    port, f"/v1beta/models/{model}:streamGenerateContent?alt=json", {}, auth,
                )
                assert status == 400 and json.loads(body)["error"]["status"] == "INVALID_ARGUMENT"
                assert request(port, f"/v1beta/models/{model}:generateContent", [], auth)[0] == 400

                with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                    def start(payload, streaming=False, conversation="gemini-thread"):
                        action = "streamGenerateContent?alt=sse" if streaming else "generateContent"
                        future = pool.submit(
                            request, port, f"/v1beta/models/{model}:{action}", payload,
                            {**auth, "X-P2MCP-Conversation-Id": conversation},
                        )
                        session = wait_for(active)[0]
                        received = tool("receive", {"request_id": session["request_id"]})
                        req = received["requests"][0]
                        assert req["model_id"] == model and req["stream"] is streaming
                        assert req["protocol"] == "gemini_generate_content"
                        assert req["request"] == payload, req
                        assert "model" not in req["request"] and "stream" not in req["request"]
                        assert req["conversation_id"] == conversation
                        return future, received

                    payload = {
                        "contents": [{"role": "user", "parts": [{"text": "Hello Gemini 世界"}]}],
                        "systemInstruction": {"parts": [{"text": "Keep native request fields."}]},
                        "generationConfig": {"temperature": 0.2},
                    }
                    for streaming in (False, True):
                        future, received = start(payload, streaming)
                        tool("respond", {"session_hash": received["session_hash"], "text": "hello 世界"})
                        status, body = future.result()
                        assert status == 200, (status, body)
                        values = frames(body) if streaming else [json.loads(body)]
                        assert any(
                            part.get("text") == "hello 世界"
                            for value in values
                            for candidate in value.get("candidates", [])
                            for part in candidate.get("content", {}).get("parts", [])
                        ), values
                        assert any(
                            candidate.get("finishReason") == "STOP"
                            for value in values for candidate in value.get("candidates", [])
                        ), values
                        # Unknown usage is never presented as a measured zero-token response.
                        assert not any(
                            value.get("usageMetadata", {}).get("totalTokenCount") == 0
                            for value in values if isinstance(value.get("usageMetadata"), dict)
                        ), values

                    calls = [
                        {"id": "call_one", "name": "shell", "arguments": {"command": "printf '世界\\n'"}},
                        {"id": "call_two", "name": "read_file", "arguments": {"path": "README.md"}},
                    ]
                    tool_payload = {
                        **payload,
                        "tools": [{"functionDeclarations": [
                            {"name": "shell", "parameters": {"type": "OBJECT", "properties": {
                                "command": {"type": "STRING"},
                            }}},
                            {"name": "read_file", "parameters": {"type": "OBJECT", "properties": {
                                "path": {"type": "STRING"},
                            }}},
                        ]}],
                    }
                    for streaming in (False, True):
                        future, received = start(tool_payload, streaming)
                        tool("respond", {"session_hash": received["session_hash"], "tool_calls": calls})
                        status, body = future.result()
                        assert status == 200, (status, body)
                        values = frames(body) if streaming else [json.loads(body)]
                        returned = [
                            part["functionCall"]
                            for value in values
                            for candidate in value.get("candidates", [])
                            for part in candidate.get("content", {}).get("parts", [])
                            if "functionCall" in part
                        ]
                        assert [
                            {"id": call["id"], "name": call["name"], "arguments": call["args"]}
                            for call in returned
                        ] == calls, returned
                        continuation = {
                            **tool_payload,
                            "contents": [
                                *payload["contents"],
                                {"role": "model", "parts": [
                                    {"functionCall": call} for call in returned
                                ]},
                                {"role": "user", "parts": [
                                    {"functionResponse": {
                                        "id": call["id"], "name": call["name"],
                                        "response": {"output": "tool result"},
                                    }}
                                    for call in returned
                                ]},
                            ],
                        }
                        future, received = start(continuation, streaming)
                        assert received["requests"][0]["request"]["contents"][-1]["parts"][0][
                            "functionResponse"
                        ]["response"]["output"] == "tool result"
                        tool("respond", {"session_hash": received["session_hash"], "text": "tools completed"})
                        assert "tools completed" in future.result()[1]

                    native = {
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": [
                                {"functionCall": {"name": "shell", "args": {"command": "pwd"}}},
                            ]},
                            "finishReason": "STOP",
                        }],
                        "usageMetadata": {
                            "promptTokenCount": 11, "candidatesTokenCount": 3, "totalTokenCount": 14,
                        },
                        "modelVersion": model,
                    }
                    future, received = start(tool_payload)
                    tool("respond", {"session_hash": received["session_hash"], "response_json": native})
                    assert json.loads(future.result()[1]) == native
                    # Native Gemini function IDs are optional, including in the next request.
                    no_id_result = {
                        **tool_payload,
                        "contents": [
                            *tool_payload["contents"],
                            native["candidates"][0]["content"],
                            {"role": "user", "parts": [{"functionResponse": {
                                "name": "shell", "response": {"output": "/workspace"},
                            }}]},
                        ],
                    }
                    future, received = start(no_id_result)
                    tool("respond", {"session_hash": received["session_hash"], "text": "native tool OK"})
                    assert "native tool OK" in future.result()[1]

                    future, received = start(payload, True)
                    handle = received["session_hash"]
                    for invalid in [
                        'data: {"candidates":[{"index":0,"content":{"parts":[{"text":"unfinished"}]}}]}\n\n',
                        'data: {"candidates":[{"index":0,"finishReason":"STOP"},{"index":1}]}\n\n',
                        'data: {"candidates":[{"index":0,"finishReason":"STOP"}]}\n\n'
                        'data: {"candidates":[{"index":0,"content":{"parts":[{"text":"late"}]}}]}\n\n',
                    ]:
                        tool("respond", {"session_hash": handle, "response_sse": invalid},
                             error="Gemini SSE" if "late" in invalid else "terminal event")
                        assert active(), "invalid reply removed the active request"
                    native_sse = (
                        'data: {"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":"native SSE"}]}}]}\n\n'
                        'data: {"candidates":[{"index":0,"finishReason":"STOP"}]}\n\n'
                        'data: {"candidates":[],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":2,"totalTokenCount":10}}\n\n'
                    )
                    tool("respond", {"session_hash": handle, "response_sse": native_sse})
                    status, body = future.result()
                    assert status == 200 and native_sse in body
                    assert frames(body)[-1]["usageMetadata"]["totalTokenCount"] == 10

                    for streaming in (False, True):
                        future, received = start(payload, streaming)
                        status, body = future.result()
                        if streaming:
                            assert status == 200, (status, body)
                            error = frames(body)[-1]["error"]
                        else:
                            assert status == 504, (status, body)
                            error = json.loads(body)["error"]
                        assert error["code"] == 504 and error["status"] == "DEADLINE_EXCEEDED", error
                        assert not active()
                print("PASS: Gemini text, parallel tools, tool results, native JSON/SSE, auth, catalog and timeout")
            finally:
                bridge.terminate()
                bridge.wait(timeout=10)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: python tests/gemini.py PATH_TO_P2MCP")
    gemini(str(Path(sys.argv[1]).resolve()))
