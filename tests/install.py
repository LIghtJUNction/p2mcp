#!/usr/bin/env python3
"""Exercise the p2mcp SSMCP installer CLI using temporary configuration files."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib


HOST = "lightjunction@ssmcp.lmm.best"
RESOURCE = "/local/p2mcp"
TARGET = "resource:/local/p2mcp"
TOKEN_ENV = "P2MCP_INSTALL_TEST_TOKEN"


def set_mcp(source, **settings):
    """Change only the simple [mcp] fields in the repository's example."""
    lines = source.splitlines(keepends=True)
    start = next(index + 1 for index, line in enumerate(lines) if line.strip() == "[mcp]")
    end = next((index for index in range(start, len(lines))
                if lines[index].lstrip().startswith("[")), len(lines))
    block = lines[start:end]
    for key, value in settings.items():
        pattern = re.compile(rf"^\s*{re.escape(key)}\s*=")
        positions = [index for index, line in enumerate(block) if pattern.match(line)]
        replacement = f"{key} = {json.dumps(value)}\n"
        assert len(positions) <= 1, (key, positions)
        if positions:
            block[positions[0]] = replacement
        else:
            block.insert(0, replacement)
    output = "".join(lines[:start] + block + lines[end:])
    parsed = tomllib.loads(output)
    assert all(parsed["mcp"][key] == value for key, value in settings.items())
    return output


def run(arguments, env, success=True):
    result = subprocess.run(arguments, env=env, capture_output=True, text=True, timeout=15)
    if success:
        assert result.returncode == 0, (arguments, result.returncode, result.stdout, result.stderr)
    else:
        assert result.returncode != 0, (arguments, result.stdout, result.stderr)
    return result


def snapshot(path):
    return path.read_bytes(), path.stat().st_mtime_ns


def verify(binary, example):
    source = example.read_text(encoding="utf-8")
    settings = tomllib.loads(source)
    port = settings["mcp"].get("port", settings.get("port"))
    expected_url = f"http://127.0.0.1:{port}/mcp"
    env = dict(os.environ)
    env.pop(TOKEN_ENV, None)

    help_main = run([binary, "--help"], env)
    assert "install" in help_main.stdout
    help_install = run([binary, "install", "--help"], env)
    assert "ssmcp" in help_install.stdout
    help_ssmcp = run([binary, "install", "ssmcp", "--help"], env)
    assert "--host" in help_ssmcp.stdout and "--ssmcp-config" in help_ssmcp.stdout

    with tempfile.TemporaryDirectory(prefix="p2mcp-install-cli-") as directory:
        root = Path(directory)
        reset_env = {**env, "XDG_CONFIG_HOME": str(root / "reset-config")}
        default_path = root / "reset-config/p2mcp/p2mcp.toml"
        run([binary, "config", "reset"], reset_env)
        assert default_path.read_text(encoding="utf-8") == source
        before = snapshot(default_path)
        run([binary, "config", "reset"], reset_env)
        assert snapshot(default_path) == before
        custom_path = root / "damaged.toml"
        custom_path.write_bytes(b"broken = [\xff")
        run([binary, "-c", str(custom_path), "config", "reset"], reset_env)
        assert custom_path.read_text(encoding="utf-8") == source
        assert snapshot(default_path) == before

        p2mcp_config = root / "p2mcp.toml"
        p2mcp_config.write_text(source.replace("127.0.0.1", "0.0.0.0"), encoding="utf-8")
        settings = tomllib.loads(p2mcp_config.read_text(encoding="utf-8"))
        assert settings["mcp"].get("host", settings.get("host")) == "0.0.0.0"

        def command(destination, config=p2mcp_config):
            return [binary, "-c", str(config), "install", "ssmcp",
                    "--host", HOST, "--ssmcp-config", str(destination)]

        def installed(destination, expected=expected_url):
            data = tomllib.loads(destination.read_text(encoding="utf-8"))
            assert data["resources"][RESOURCE]["url"] == expected, data
            assert data["hosts"][HOST]["mounts"]["/p2mcp"] == TARGET, data
            return data

        # Creation must work without an existing config, directory, or running service.
        destination = root / "new directory" / "ssmcp.toml"
        run(command(destination), env)
        installed(destination)
        before = snapshot(destination)
        run(command(destination), env)
        assert snapshot(destination) == before, "repeated install rewrote the configuration"

        # Existing unrelated mounts, host settings, and comments remain intact.
        preserved = root / "existing.toml"
        original = (
            "# keep this configuration\n"
            "[mounts]\n"
            "'/bash' = '!bash' # keep shell\n"
            "'/$$skills' = '~/.agents/skills'\n\n"
            f"[hosts.\"{HOST}\"]\n"
            "alias = 'dev' # keep alias\n"
        )
        preserved.write_text(original, encoding="utf-8")
        run(command(preserved), env)
        data = installed(preserved)
        assert data["mounts"] == {"/bash": "!bash", "/$$skills": "~/.agents/skills"}
        assert data["hosts"][HOST]["alias"] == "dev"
        output = preserved.read_text(encoding="utf-8")
        for fragment in ("# keep this configuration", "'/bash' = '!bash' # keep shell",
                         "alias = 'dev' # keep alias"):
            assert fragment in output, fragment

        # The referenced secret is deliberately absent from the installer environment.
        authenticated_config = root / "authenticated-p2mcp.toml"
        authenticated_config.write_text(set_mcp(source, token_env=TOKEN_ENV), encoding="utf-8")
        authenticated = root / "authenticated-ssmcp.toml"
        run(command(authenticated, authenticated_config), env)
        assert installed(authenticated)["resources"][RESOURCE]["bearer_token_env_var"] == TOKEN_ENV
        before = snapshot(authenticated)
        run(command(authenticated, authenticated_config), env)
        assert snapshot(authenticated) == before

        # Both wildcard listener families become usable loopback HTTP resource URLs.
        ipv6_config = root / "ipv6-p2mcp.toml"
        ipv6_config.write_text(set_mcp(source, host="::"), encoding="utf-8")
        ipv6_destination = root / "ipv6-ssmcp.toml"
        run(command(ipv6_destination, ipv6_config), env)
        installed(ipv6_destination, f"http://[::1]:{port}/mcp")

        # Resource/mount conflicts and malformed TOML fail before changing the file.
        conflicts = {
            "resource": f"# keep resource\n[resources.\"{RESOURCE}\"]\nurl = 'http://127.0.0.1:65534/other'\n",
            "mount": f"# keep mount\n[hosts.\"{HOST}\".mounts]\n'/p2mcp' = 'resource:/local/other'\n",
            "shared_mount": "# keep shared mount\n[mounts]\n'/p2mcp/' = '!other'\n",
            "malformed": "# keep invalid source for repair\ninvalid = [\n",
        }
        for name, contents in conflicts.items():
            conflict = root / f"conflict-{name}.toml"
            conflict.write_text(contents, encoding="utf-8")
            before = snapshot(conflict)
            run(command(conflict), env, success=False)
            assert snapshot(conflict) == before, f"{name} conflict changed the original file"

        # SSMCP accepts local HTTP upstreams; unsupported hosts must not create a bad mount.
        for name, host in (("remote", "example.com"), ("credentials", "user@127.0.0.1"),
                           ("query", "127.0.0.1?extra=value")):
            invalid_config = root / f"invalid-{name}-p2mcp.toml"
            invalid_config.write_text(set_mcp(source, host=host), encoding="utf-8")
            unchanged = root / f"invalid-{name}-ssmcp.toml"
            unchanged.write_text(original, encoding="utf-8")
            before = snapshot(unchanged)
            run(command(unchanged, invalid_config), env, success=False)
            assert snapshot(unchanged) == before, f"invalid {name} changed the SSMCP config"

        # A required host is enforced by the CLI, before any config is written.
        missing_host = root / "missing-host.toml"
        result = run([binary, "-c", str(p2mcp_config), "install", "ssmcp",
                      "--ssmcp-config", str(missing_host)], env, success=False)
        assert "--host" in result.stderr
        assert not missing_host.exists()

    print("Config reset and SSMCP install CLI: help, creation, byte/mtime idempotency, preservation, "
          "token reference, IPv4/IPv6 wildcard URLs, and conflict rejection passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="path to the built p2mcp executable")
    parser.add_argument("example", type=Path, nargs="?", help="path to p2mcp.example.toml")
    arguments = parser.parse_args()
    example = arguments.example
    if example is None:
        candidates = (Path(__file__).resolve().parent.parent / "p2mcp.example.toml",
                      Path.cwd() / "p2mcp.example.toml")
        example = next((path for path in candidates if path.is_file()), None)
        if example is None:
            parser.error("provide the path to the repository's p2mcp.example.toml")
    verify(str(arguments.binary.resolve()), example.resolve())


if __name__ == "__main__":
    main()
