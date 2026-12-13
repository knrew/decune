#!/bin/sh
set -eu

version='__DECUNE_VERSION__'
install_dir="${DECUNE_INSTALL_DIR:-}"

usage() {
  cat <<HELP
Usage: install.sh [--dir <install-dir>]

Installs decune $version from GitHub Releases.

Options:
  --dir <install-dir>  Install directory. Defaults to DECUNE_INSTALL_DIR or \$HOME/.local/bin.
  -h, --help           Show this help.
HELP
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dir)
      if [ -z "${2:-}" ]; then
        echo "error: --dir requires a value" >&2
        exit 2
      fi
      install_dir="$2"
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "$install_dir" ]; then
  install_dir="${HOME:?Set HOME, DECUNE_INSTALL_DIR or --dir}/.local/bin"
fi

case "$(uname -s)" in
  Linux) os_target="unknown-linux-musl" ;;
  Darwin) os_target="apple-darwin" ;;
  *)
    echo "error: unsupported OS: $(uname -s)" >&2
    exit 1
    ;;
esac

case "$(uname -m)" in
  x86_64 | amd64) arch_target="x86_64" ;;
  arm64 | aarch64) arch_target="aarch64" ;;
  *)
    echo "error: unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

root="decune-v${version}-${arch_target}-${os_target}"
archive="$root.tar.gz"
base_url="https://github.com/knrew/decune/releases/download/v$version"
tmpdir="$(mktemp -d "${TMPDIR:-/tmp}/decune.XXXXXXXXXX")"

cleanup() {
  rm -rf "$tmpdir"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

for asset in "$archive" SHA256SUMS; do
  curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL -o "$tmpdir/$asset" "$base_url/$asset"
done

(
  cd "$tmpdir"
  if command -v sha256sum >/dev/null 2>&1; then
    checksum="$(sha256sum "$archive")"
  elif command -v shasum >/dev/null 2>&1; then
    checksum="$(shasum -a 256 "$archive")"
  else
    echo "error: sha256sum or shasum is required" >&2
    exit 1
  fi
  if ! grep -Fxq "$checksum" SHA256SUMS; then
    echo "error: missing or incorrect checksum for $archive" >&2
    exit 1
  fi
  tar -xzf "$archive"
)

mkdir -p "$install_dir"
install -m 0755 "$tmpdir/$root/decune" "$install_dir/decune"
echo "Installed decune $version to $install_dir/decune"
case ":${PATH:-}:" in
  *":$install_dir:"*) ;;
  *) echo "Add $install_dir to your PATH to run decune." ;;
esac
