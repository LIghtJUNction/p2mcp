#!/usr/bin/env python3
"""Build release archives/checksums and refresh an existing AUR checkout."""
import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
TARGETS = (
    "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin", "aarch64-apple-darwin",
)


def version(value):
    value = value.removeprefix("v")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", value):
        raise ValueError("expected a stable version such as 0.1.9")
    return value


def manifest_version():
    return version(tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"])


def check_tag(tag):
    expected = f"v{manifest_version()}"
    if tag != expected:
        raise ValueError(f"tag {tag!r} does not match Cargo.toml ({expected})")
    print(expected)


def package(binary, target, output):
    release_version = manifest_version()
    binary = Path(binary).resolve()
    actual = subprocess.check_output([str(binary), "--version"], text=True).strip()
    if actual != f"p2mcp {release_version}":
        raise ValueError(f"binary version mismatch: {actual!r}")
    files = {
        "p2mcp": binary,
        "p2mcp.example.toml": ROOT / "p2mcp.example.toml",
        "README.md": ROOT / "README.md",
        "LICENSE": ROOT / "LICENSE",
        "codex-LICENSE": ROOT / "contrib/codex/LICENSE",
        "codex-NOTICE": ROOT / "contrib/codex/NOTICE",
    }
    if "linux" in target:
        files["p2mcp.service"] = ROOT / "contrib/p2mcp.service"
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"p2mcp-{target}.tar.gz"
    epoch = int(os.environ.get("SOURCE_DATE_EPOCH", "0"))
    with archive.open("wb") as destination:
        with gzip.GzipFile(filename="", fileobj=destination, mode="wb", mtime=epoch) as compressed:
            with tarfile.open(fileobj=compressed, mode="w") as bundle:
                for name, source in sorted(files.items()):
                    contents = source.read_bytes()
                    info = tarfile.TarInfo(f"p2mcp/{name}")
                    info.size = len(contents)
                    info.mode = 0o755 if name == "p2mcp" else 0o644
                    info.mtime = epoch
                    bundle.addfile(info, io.BytesIO(contents))
                contents = f"{release_version}\n".encode()
                info = tarfile.TarInfo("p2mcp/VERSION")
                info.size, info.mode, info.mtime = len(contents), 0o644, epoch
                bundle.addfile(info, io.BytesIO(contents))
    print(archive)


def sha256(path):
    with Path(path).open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def checksums(directory):
    directory = Path(directory)
    paths = sorted(directory.glob("p2mcp-*.tar.gz"))
    if not paths:
        raise ValueError("no release archives found")
    installer = directory / "install.sh"
    if installer.is_file():
        paths.append(installer)
    destination = directory / "SHA256SUMS"
    destination.write_text("".join(f"{sha256(path)}  {path.name}\n" for path in paths))
    print(destination)


def aur(release_version, checkout, archive=None):
    release_version = version(release_version)
    checkout = Path(checkout).resolve()
    if not (checkout / ".git").exists():
        raise ValueError("AUR destination must be an existing p2mcp Git checkout")
    remote = subprocess.check_output(
        ["git", "-C", str(checkout), "remote", "get-url", "origin"], text=True
    ).strip()
    if remote not in {
        "ssh://aur@aur.archlinux.org/p2mcp.git",
        "aur@aur.archlinux.org:p2mcp.git",
        "https://aur.archlinux.org/p2mcp.git",
    }:
        raise ValueError(f"unexpected AUR origin: {remote}")
    status = subprocess.check_output(
        ["git", "-C", str(checkout), "status", "--porcelain"], text=True
    )
    if status:
        raise ValueError("AUR checkout has uncommitted changes; review them before updating")
    url = f"https://github.com/LIghtJUNction/p2mcp/archive/refs/tags/v{release_version}.tar.gz"
    if archive:
        contents = Path(archive).read_bytes()
    else:
        with urllib.request.urlopen(url, timeout=60) as response:
            contents = response.read()
    with tarfile.open(fileobj=io.BytesIO(contents), mode="r:gz") as source:
        manifest = source.extractfile(f"p2mcp-{release_version}/Cargo.toml")
        if manifest is None:
            raise ValueError("source archive is missing Cargo.toml")
        source_version = tomllib.loads(manifest.read().decode())["package"]["version"]
        if source_version != release_version:
            raise ValueError(f"source archive version {source_version!r} does not match {release_version}")
    digest = hashlib.sha256(contents).hexdigest()
    replacements = {"@VERSION@": release_version, "@SHA256@": digest}
    for name in ("PKGBUILD", ".SRCINFO"):
        content = (ROOT / f"packaging/aur/{name}.in").read_text()
        for old, new in replacements.items():
            content = content.replace(old, new)
        (checkout / name).write_text(content)
    print(f"Updated {checkout} to {release_version}; SHA256 {digest}")
    print("Review PKGBUILD and .SRCINFO, then commit and push this AUR checkout.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("check-tag")
    command.add_argument("tag")
    command = commands.add_parser("package")
    command.add_argument("--binary", required=True)
    command.add_argument("--target", choices=TARGETS, required=True)
    command.add_argument("--output", required=True)
    command = commands.add_parser("checksums")
    command.add_argument("directory")
    command = commands.add_parser("aur")
    command.add_argument("--version", required=True)
    command.add_argument("--checkout", required=True)
    command.add_argument("--source-archive", help="Use an already downloaded source archive")
    args = parser.parse_args()
    try:
        if args.command == "check-tag":
            check_tag(args.tag)
        elif args.command == "package":
            package(args.binary, args.target, args.output)
        elif args.command == "checksums":
            checksums(args.directory)
        else:
            aur(args.version, args.checkout, args.source_archive)
    except (ValueError, OSError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"release: {error}\n")


if __name__ == "__main__":
    main()
