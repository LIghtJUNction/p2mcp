#!/usr/bin/env python3
"""Offline release/installer acceptance tests; no download or user config changes."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
TARGETS = {
    ("Linux", "x86_64"): "x86_64-unknown-linux-musl",
    ("Linux", "aarch64"): "aarch64-unknown-linux-musl",
    ("Darwin", "x86_64"): "x86_64-apple-darwin",
    ("Darwin", "arm64"): "aarch64-apple-darwin",
}


def run(args, env=None, cwd=None, success=True):
    result = subprocess.run(
        args, env=env, cwd=cwd, text=True, capture_output=True, timeout=30,
    )
    if success:
        assert result.returncode == 0, (args, result.stdout, result.stderr)
    else:
        assert result.returncode != 0, (args, result.stdout, result.stderr)
    return result


def executable(path, content):
    path.write_text(content)
    path.chmod(0o755)


def main(release_archive=None):
    with tempfile.TemporaryDirectory(prefix="p2mcp-distribution-") as temporary:
        root = Path(temporary)
        fixture = root / "downloads"
        fixture.mkdir()
        binary = root / "fixture-p2mcp"
        executable(binary, f"#!/bin/sh\nprintf 'p2mcp {VERSION}\\n'\n")
        for target in TARGETS.values():
            run([sys.executable, str(ROOT / "scripts/release.py"), "package",
                 "--binary", str(binary), "--target", target, "--output", str(fixture)])
            with tarfile.open(fixture / f"p2mcp-{target}.tar.gz") as archive:
                names = set(archive.getnames())
                assert {"p2mcp/p2mcp", "p2mcp/VERSION", "p2mcp/LICENSE",
                        "p2mcp/codex-LICENSE", "p2mcp/codex-NOTICE",
                        "p2mcp/p2mcp.example.toml", "p2mcp/README.md"} <= names
                assert ("p2mcp/p2mcp.service" in names) == ("linux" in target)
                assert archive.getmember("p2mcp/p2mcp").mode == 0o755
        run([sys.executable, str(ROOT / "scripts/release.py"), "checksums", str(fixture)])
        hashes = (fixture / "SHA256SUMS").read_text()
        for line in hashes.splitlines():
            digest, name = line.split()
            assert digest == hashlib.sha256((fixture / name).read_bytes()).hexdigest()
        print("PASS: release archives contain executable, configuration and all licenses")

        shim = root / "shim"
        shim.mkdir()
        executable(shim / "uname", f"""#!{sys.executable}
import os, sys
print(os.environ["FIXTURE_OS"] if sys.argv[1] == "-s" else os.environ["FIXTURE_ARCH"])
""")
        executable(shim / "curl", f"""#!{sys.executable}
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
with open(os.environ["FIXTURE_REQUESTS"], "a") as output:
    output.write(json.dumps(args) + "\\n")
name = args[-1].rsplit("/", 1)[-1]
if name == os.environ.get("FIXTURE_FAIL"):
    sys.exit(22)
assert "--proto" in args and args[args.index("--proto") + 1] == "=https"
shutil.copyfile(pathlib.Path(os.environ["FIXTURE_DOWNLOADS"]) / name,
                args[args.index("--output") + 1])
""")
        env = {**os.environ, "PATH": f"{shim}{os.pathsep}{os.environ['PATH']}",
               "FIXTURE_DOWNLOADS": str(fixture), "FIXTURE_REQUESTS": str(root / "requests"),
               "P2MCP_PREFIX": "", "P2MCP_VERSION": ""}
        for (system, arch), target in TARGETS.items():
            case = root / target
            home = case / "home"
            home.mkdir(parents=True)
            prefix = case / "local prefix"
            case_env = {**env, "HOME": str(home), "XDG_CONFIG_HOME": str(home / "config"),
                        "FIXTURE_OS": system, "FIXTURE_ARCH": arch}
            install = ["sh", str(ROOT / "install.sh"), "--version", f"v{VERSION}",
                       "--prefix", str(prefix)]
            result = run(install, env=case_env)
            assert f"Installed p2mcp {VERSION}" in result.stdout
            installed = prefix / "bin/p2mcp"
            assert run([str(installed), "--version"]).stdout.strip() == f"p2mcp {VERSION}"
            config = home / "config/p2mcp/p2mcp.toml"
            assert config.read_bytes() == (ROOT / "p2mcp.example.toml").read_bytes()
            assert config.stat().st_mode & 0o777 == 0o600
            config.write_text("# keep my model settings\n")
            config_time = config.stat().st_mtime_ns
            service = home / "config/systemd/user/p2mcp.service"
            if system == "Linux":
                assert f'ExecStart="{prefix}/bin/p2mcp"' in service.read_text()
                assert f'--config "{config}"' in service.read_text()
                service.write_text("# keep my custom service\n")
                service_time = service.stat().st_mtime_ns
            else:
                assert not service.exists()
            run(install, env=case_env)
            assert config.read_text() == "# keep my model settings\n"
            assert config.stat().st_mtime_ns == config_time
            if system == "Linux":
                assert service.read_text() == "# keep my custom service\n"
                assert service.stat().st_mtime_ns == service_time
            requests = [json.loads(line) for line in (root / "requests").read_text().splitlines()]
            assert any(f"/v{VERSION}/p2mcp-{target}.tar.gz" in args[-1] for args in requests)
            print(f"PASS: {target} install, repeat install, paths with spaces and preserved settings")

        case_env = {**env, "HOME": str(root / "latest-home"),
                    "XDG_CONFIG_HOME": str(root / "latest-config"),
                    "FIXTURE_OS": "Linux", "FIXTURE_ARCH": "x86_64"}
        prefix = root / "latest-prefix"
        install = ["sh", str(ROOT / "install.sh"), "--prefix", str(prefix)]
        run(install, env=case_env)
        requests = [json.loads(line) for line in (root / "requests").read_text().splitlines()]
        assert any("/latest/download/" in args[-1] for args in requests)
        installed = prefix / "bin/p2mcp"
        previous = installed.read_bytes()
        # Corrupt the selected target's checksum regardless of archive sort order.
        selected = "p2mcp-x86_64-unknown-linux-musl.tar.gz"
        (fixture / "SHA256SUMS").write_text("\n".join(
            f"{'0' * 64}  {selected}" if line.endswith(selected) else line
            for line in hashes.splitlines()) + "\n")
        result = run(install, env=case_env, success=False)
        assert "checksum mismatch" in result.stderr
        assert installed.read_bytes() == previous
        (fixture / "SHA256SUMS").write_text(hashes)
        result = run(install, env={**case_env, "FIXTURE_FAIL": selected}, success=False)
        assert installed.read_bytes() == previous
        run(install + ["--version", "9.9.9"], env=case_env, success=False)
        assert installed.read_bytes() == previous
        run(install + ["--version", "broken/path"], env=case_env, success=False)
        run(install, env={**case_env, "FIXTURE_ARCH": "mips"}, success=False)
        assert not list((prefix / "bin").glob(".p2mcp-install-*"))
        print("PASS: latest release, checksum/download/version failures preserve the previous binary")

        if release_archive:
            release_archive = Path(release_archive).resolve()
            actual_downloads = root / "actual-downloads"
            actual_downloads.mkdir()
            shutil.copyfile(release_archive, actual_downloads / release_archive.name)
            run([sys.executable, str(ROOT / "scripts/release.py"), "checksums", str(actual_downloads)])
            target = release_archive.name.removeprefix("p2mcp-").removesuffix(".tar.gz")
            system, arch = next(key for key, value in TARGETS.items() if value == target)
            actual_prefix = root / "actual-prefix"
            actual_env = {**env, "HOME": str(root / "actual-home"),
                          "XDG_CONFIG_HOME": str(root / "actual-config"),
                          "FIXTURE_DOWNLOADS": str(actual_downloads),
                          "FIXTURE_OS": system, "FIXTURE_ARCH": arch}
            run(["sh", str(ROOT / "install.sh"), "--version", VERSION,
                 "--prefix", str(actual_prefix)], env=actual_env)
            result = run([str(actual_prefix / "bin/p2mcp"), "wrap", "--help"], env=actual_env)
            assert "harness" in result.stdout.lower()
            print(f"PASS: built {target} release installs and runs through install.sh")

        aur = root / "aur"
        run(["git", "init", "--quiet", str(aur)])
        run(["git", "-C", str(aur), "remote", "add", "origin",
             "ssh://aur@aur.archlinux.org/p2mcp.git"])
        source = root / "source.tar.gz"
        with tarfile.open(source, "w:gz") as archive:
            manifest = f'[package]\nname = "p2mcp"\nversion = "{VERSION}"\n'.encode()
            info = tarfile.TarInfo(f"p2mcp-{VERSION}/Cargo.toml")
            info.size = len(manifest)
            archive.addfile(info, io.BytesIO(manifest))
        run([sys.executable, str(ROOT / "scripts/release.py"), "aur", "--version", VERSION,
             "--checkout", str(aur), "--source-archive", str(source)])
        assert f"pkgver={VERSION}" in (aur / "PKGBUILD").read_text()
        assert hashlib.sha256(source.read_bytes()).hexdigest() in (aur / ".SRCINFO").read_text()
        if shutil.which("makepkg"):
            actual = run(["makepkg", "--printsrcinfo"], cwd=aur).stdout
            assert actual == (aur / ".SRCINFO").read_text(), actual
        run([sys.executable, str(ROOT / "scripts/release.py"), "aur", "--version", VERSION,
             "--checkout", str(aur), "--source-archive", str(source)], success=False)
        print("PASS: AUR metadata rendering, source checksum and dirty-checkout protection")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release-archive", help="Also install and execute a native release archive")
    main(parser.parse_args().release_archive)
