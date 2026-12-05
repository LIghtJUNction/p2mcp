#!/bin/sh
# Install a published p2mcp release without changing existing user configuration.
set -eu

fail() { printf 'p2mcp: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'USAGE'
Usage: sh install.sh [--version VERSION] [--prefix DIRECTORY]
Install the latest release to ~/.local, or select a published version.
P2MCP_VERSION and P2MCP_PREFIX provide the same defaults.
Existing p2mcp configuration and user service files are preserved.
USAGE
}

version=${P2MCP_VERSION:-latest}
prefix=${P2MCP_PREFIX:-"$HOME/.local"}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version|--prefix)
            [ "$#" -ge 2 ] || fail "$1 requires a value"
            case "$1" in --version) version=$2 ;; --prefix) prefix=$2 ;; esac
            shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) fail "unknown option: $1" ;;
    esac
done
case "$prefix" in /*) ;; *) fail "--prefix must be an absolute path" ;; esac
if [ "$version" != latest ]; then
    version=${version#v}
    printf '%s\n' "$version" | LC_ALL=C grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' ||
        fail "version must have the form 0.1.9 or v0.1.9"
fi

case "$(uname -s)" in
    Linux) platform=unknown-linux-musl ;;
    Darwin) platform=apple-darwin ;;
    *) fail "supported systems: Linux and macOS" ;;
esac
case "$(uname -m)" in
    x86_64|amd64) architecture=x86_64 ;;
    aarch64|arm64) architecture=aarch64 ;;
    *) fail "supported architectures: x86_64 and aarch64/arm64" ;;
esac
target=$architecture-$platform
asset=p2mcp-$target.tar.gz
repository=https://github.com/LIghtJUNction/p2mcp
if [ "$version" = latest ]; then
    downloads=$repository/releases/latest/download
else
    downloads=$repository/releases/download/v$version
fi
command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar >/dev/null 2>&1 || fail "tar is required"
if command -v sha256sum >/dev/null 2>&1; then
    checksum() { sha256sum "$1" | awk '{print $1}'; }
elif command -v shasum >/dev/null 2>&1; then
    checksum() { shasum -a 256 "$1" | awk '{print $1}'; }
else
    fail "sha256sum or shasum is required"
fi
temporary=$(mktemp -d "${TMPDIR:-/tmp}/p2mcp-install.XXXXXXXX")
pending_binary=
cleanup() {
    [ -z "$pending_binary" ] || rm -f "$pending_binary"
    rm -rf "$temporary"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
download() {
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
        --connect-timeout 15 --max-time 180 --retry 2 --output "$2" "$1"
}
printf 'Downloading p2mcp for %s...\n' "$target"
download "$downloads/$asset" "$temporary/$asset"
download "$downloads/SHA256SUMS" "$temporary/SHA256SUMS"
expected=$(awk -v name="$asset" '$2 == name || $2 == "*" name {print tolower($1)}' "$temporary/SHA256SUMS")
[ "${#expected}" -eq 64 ] || fail "release checksum is missing or ambiguous for $asset"
case "$expected" in *[!0-9a-f]*) fail "invalid release checksum for $asset" ;; esac
[ "$(checksum "$temporary/$asset")" = "$expected" ] || fail "checksum mismatch for $asset"

tar -xzf "$temporary/$asset" -C "$temporary" p2mcp
bundle=$temporary/p2mcp
for file in p2mcp VERSION p2mcp.example.toml README.md LICENSE codex-LICENSE codex-NOTICE; do
    [ -f "$bundle/$file" ] || fail "release is missing $file"
done
installed_version=$(cat "$bundle/VERSION")
printf '%s\n' "$installed_version" | LC_ALL=C grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' ||
    fail "release contains an invalid version"
[ "$version" = latest ] || [ "$version" = "$installed_version" ] ||
    fail "requested $version, archive contains $installed_version"
[ "$("$bundle/p2mcp" --version)" = "p2mcp $installed_version" ] ||
    fail "downloaded binary cannot run or has the wrong version"

config_home=${XDG_CONFIG_HOME:-"$HOME/.config"}
case "$config_home" in /*) ;; *) config_home=$HOME/.config ;; esac
config_dir=$config_home/p2mcp
mkdir -p "$prefix/bin" "$prefix/share/doc/p2mcp" "$prefix/share/licenses/p2mcp" "$config_dir"
install -m644 "$bundle/README.md" "$bundle/p2mcp.example.toml" "$prefix/share/doc/p2mcp/"
install -m644 "$bundle/LICENSE" "$bundle/codex-LICENSE" "$bundle/codex-NOTICE" "$prefix/share/licenses/p2mcp/"
if [ ! -e "$config_dir/p2mcp.toml" ] && [ ! -L "$config_dir/p2mcp.toml" ]; then
    install -m600 "$bundle/p2mcp.example.toml" "$config_dir/p2mcp.toml"
fi
if [ "$platform" = unknown-linux-musl ]; then
    [ -f "$bundle/p2mcp.service" ] || fail "release is missing p2mcp.service"
    service_dir=$config_home/systemd/user
    mkdir -p "$service_dir"
    if [ ! -e "$service_dir/p2mcp.service" ] && [ ! -L "$service_dir/p2mcp.service" ]; then
        # Quoted systemd arguments still expand % specifiers and $ variables.
        service_escape() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g; s/\$/$$/g'; }
        binary_path=$(service_escape "$prefix/bin/p2mcp")
        config_path=$(service_escape "$config_dir/p2mcp.toml")
        environment_path=$(service_escape "$config_dir/environment")
        cat > "$temporary/p2mcp.service" <<SERVICE
[Unit]
Description=p2mcp AI harness bridge
After=network.target

[Service]
Type=exec
EnvironmentFile=-"$environment_path"
ExecStart="$binary_path" --config "$config_path"
Restart=on-failure
RestartSec=2s

[Install]
WantedBy=default.target
SERVICE
        install -m644 "$temporary/p2mcp.service" "$service_dir/p2mcp.service"
    fi
fi
# Only replace the running executable after download, checksum and setup succeed.
[ ! -d "$prefix/bin/p2mcp" ] || fail "$prefix/bin/p2mcp is a directory"
pending_binary=$prefix/bin/.p2mcp-install-$$
install -m755 "$bundle/p2mcp" "$pending_binary"
mv -f "$pending_binary" "$prefix/bin/p2mcp"
pending_binary=
printf 'Installed p2mcp %s to %s/bin/p2mcp\n' "$installed_version" "$prefix"
printf 'Configuration: %s/p2mcp.toml\n' "$config_dir"
case ":$PATH:" in *":$prefix/bin:"*) ;; *) printf 'Add %s/bin to PATH to use p2mcp.\n' "$prefix" ;; esac
if [ "$platform" = unknown-linux-musl ]; then
    printf 'To start the user service: systemctl --user daemon-reload && systemctl --user enable --now p2mcp.service\n'
else
    printf 'To start the bridge: "%s/bin/p2mcp" --config "%s/p2mcp.toml"\n' "$prefix" "$config_dir"
fi
