#!/usr/bin/env python3
"""Real Codex compaction acceptance: python tests/compaction.py /path/to/p2mcp."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import uuid

from smoke import ports, request, rpc, start_mcp, wait_for


MODEL = "p2mcp-compaction"
FINAL = "P2MCP_COMPACTION_OK"
PROMPT = "Run the isolated automatic-compaction acceptance test, then reply exactly " + FINAL + "."
DETAIL = "P2MCP_COMPACT_DETAIL "
CALL_ID = "call_p2mcp_compaction"


class DeadlineExpired(RuntimeError):
    pass


def stop(process):
    """Stop only this test's process group, with bounded waits."""
    if process is None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=2)
    except subprocess.TimeoutExpired:
        pass
    finally:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=2)
        if process.stdin is not None:
            process.stdin.close()


def log_tail(paths):
    parts = []
    for path in paths:
        with path.open("rb") as stream:
            stream.seek(0, os.SEEK_END)
            stream.seek(max(0, stream.tell() - 1250))
            parts.append(f"\n--- {path.name} ---\n" + stream.read().decode(errors="replace"))
    return "".join(parts)[-5000:]


def compaction(binary):
    deadline = time.monotonic() + 85

    def expired(_signum, _frame):
        raise DeadlineExpired("85-second compaction acceptance deadline exceeded")

    def remaining():
        left = deadline - time.monotonic()
        if left <= 0:
            expired(None, None)
        return left

    previous_handler = signal.signal(signal.SIGALRM, expired)
    signal.setitimer(signal.ITIMER_REAL, remaining())
    bridge = child = None
    passed = False
    try:
        with tempfile.TemporaryDirectory(prefix="p2mcp-compaction-", dir="/var/tmp") as directory:
            root = Path(directory)
            (root / "codex").mkdir()
            (root / "state").mkdir()
            config = root / "p2mcp.toml"
            port = ports(1)[0]
            config.write_text(f'''response_timeout_secs = 90
codex_model = "{MODEL}"
[mcp]
port = {port}
[[models]]
id = "{MODEL}"
port = {port}
base_path = "/codex"
protocol = "openai_responses"
''')
            env = {**os.environ, "CODEX_HOME": str(root / "codex"),
                   "XDG_STATE_HOME": str(root / "state")}
            logs = [root / name for name in (
                "bridge.stdout", "bridge.stderr", "codex.stdout", "codex.stderr",
            )]
            with ExitStack() as stack:
                streams = [stack.enter_context(path.open("wb")) for path in logs]
                try:
                    bridge = subprocess.Popen(
                        [binary, "--config", str(config), "--stdio"], cwd=directory,
                        stdin=subprocess.PIPE, stdout=streams[0], stderr=streams[1],
                        env=env, start_new_session=True,
                    )

                    def http(message):
                        remaining()
                        assert bridge.poll() is None, "bridge exited before completion"
                        status, body = request(port, "/mcp", message, {
                            "MCP-Protocol-Version": "2025-11-25",
                        })
                        assert status in (200, 202), f"MCP HTTP {status}: {body[-1000:]}"
                        reply = json.loads(body) if body else None
                        assert not (reply and "error" in reply), str(reply)[-1000:]
                        return reply

                    def tool(name, args=None):
                        result = http(rpc("tools/call", {
                            "name": name, "arguments": args or {},
                        }))["result"]
                        assert not result.get("isError"), str(result)[-1000:]
                        return result["structuredContent"]

                    wait_for(lambda: request(port, "/codex/v1/models")[0] == 200,
                             timeout=remaining())
                    start_mcp(http)
                    child = subprocess.Popen(
                        [binary, "--config", str(config), "wrap", "codex", "exec",
                         "--ignore-user-config", "--ignore-rules", "--ephemeral",
                         "--skip-git-repo-check", "--color", "never",
                         "-c", "model_auto_compact_token_limit=20000",
                         "-c", "tool_output_token_limit=40000", PROMPT],
                        cwd=directory, stdin=subprocess.DEVNULL,
                        stdout=streams[2], stderr=streams[3], env=env,
                        start_new_session=True,
                    )
                    seen = set()

                    def pending():
                        sessions = tool("list_sessions", {"model_id": MODEL})["sessions"]
                        return [item for item in sessions
                                if item["active"] and item["session_id"] not in seen]

                    def receive(kind, include_tools=False):
                        def ready():
                            active = pending()
                            assert child.poll() is None or active, "Codex exited before next request"
                            return active

                        active = wait_for(ready, timeout=remaining())
                        assert len(active) == 1, "expected exactly one active Codex request"
                        session_id = active[0]["session_id"]
                        result = tool("receive", {
                            "model_id": MODEL, "session_id": session_id,
                            "include_tools": include_tools,
                        })
                        assert len(result["requests"]) == 1, "expected one received request"
                        body = result["requests"][0]["request"]
                        metadata = json.loads(body["client_metadata"]["x-codex-turn-metadata"])
                        assert metadata.get("request_kind") == kind, (
                            f"expected {kind}, got {metadata.get('request_kind')}; "
                            f"compaction={metadata.get('compaction')}"
                        )
                        seen.add(session_id)
                        return result["session_hash"], body, metadata

                    def respond(handle, **reply):
                        assert tool("respond", {"session_hash": handle, **reply})["delivered"]

                    handle, first, first_meta = receive("turn", include_tools=True)
                    assert any(item.get("name") == "exec_command" for item in first["tools"]), (
                        "Codex did not expose exec_command"
                    )
                    initial = json.dumps(first["input"], ensure_ascii=False)
                    initial += first.get("instructions") or ""
                    assert len(initial.encode()) < 60000, "fixed context too large for the 20k test threshold"
                    assert PROMPT in initial, "initial request lost the acceptance task"
                    command = shlex.join([sys.executable, "-c", f"print({DETAIL!r} * 6500)"])
                    respond(handle, tool_calls=[{
                        "id": CALL_ID, "name": "exec_command", "arguments": {
                            "cmd": command, "workdir": directory,
                            "max_output_tokens": 40000, "yield_time_ms": 1000,
                        },
                    }])
                    print("R1: turn; requested 136500 characters of real exec output", flush=True)

                    handle, compact, compact_meta = receive("compaction")
                    expected = {"trigger": "auto", "reason": "context_limit",
                                "implementation": "responses", "phase": "mid_turn"}
                    assert all(compact_meta.get("compaction", {}).get(key) == value
                               for key, value in expected.items()), compact_meta.get("compaction")
                    outputs = [item for item in compact["input"]
                               if item.get("type") == "function_call_output"
                               and item.get("call_id") == CALL_ID]
                    assert len(outputs) == 1, "compaction request lost the exec result"
                    output = outputs[0]["output"]
                    output = output if isinstance(output, str) else json.dumps(output)
                    assert output.count(DETAIL) == 6500, "exec payload was truncated before compaction"
                    assert "exited with code 0" in output or "Exit code: 0" in output, "exec did not succeed"
                    last = compact["input"][-1]
                    assert last.get("role") == "user" and (
                        "You are performing a CONTEXT CHECKPOINT COMPACTION." in json.dumps(last)
                    ), "compaction request lacks the native summarization prompt"
                    summary = "P2MCP_COMPACT_SUMMARY_" + uuid.uuid4().hex[:12]
                    respond(handle, text=(
                        f"{summary}\nThe isolated test's exec command successfully printed all 6500 "
                        f"payload repetitions. The remaining task is to reply exactly {FINAL}. "
                        "Do not repeat the command or payload."
                    ))
                    print(f"R2: compaction {json.dumps(expected)}; exec detail repetitions=6500", flush=True)

                    handle, continued, continued_meta = receive("turn")
                    continuation = json.dumps(continued["input"], ensure_ascii=False)
                    assert summary in continuation and PROMPT in continuation, "continuation lost summary or task"
                    assert DETAIL * 100 not in continuation, "continuation retained the large raw payload"
                    for key in ("thread_id", "turn_id"):
                        assert first_meta.get(key), f"initial request lacks {key}"
                        assert first_meta[key] == compact_meta.get(key) == continued_meta.get(key), (
                            f"compaction changed {key}"
                        )
                    respond(handle, text=FINAL)
                    print("R3: same turn continued with summary and original task; large payload removed", flush=True)

                    def finished():
                        if child.poll() is not None:
                            return True
                        assert not pending(), "unexpected extra request after the final reply"
                        return False

                    wait_for(finished, timeout=remaining())
                    assert child.returncode == 0, f"Codex exit status {child.returncode}"
                    assert FINAL in logs[2].read_text(errors="replace"), "Codex did not display the final marker"
                    passed = True
                finally:
                    signal.setitimer(signal.ITIMER_REAL, 0)
                    try:
                        stop(child)
                    finally:
                        stop(bridge)
                        if not passed:
                            print(log_tail(logs), file=sys.stderr, flush=True)
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous_handler)
    print("p2mcp real Codex automatic compaction acceptance passed", flush=True)


if __name__ == "__main__":
    try:
        compaction(str(Path(sys.argv[1]).resolve()))
    except Exception as error:
        print(f"compaction: FAIL: {error}", file=sys.stderr)
        sys.exit(1)
