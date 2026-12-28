#!/bin/sh
# Download and install the latest agentvc release (agentvc + agentvcd with the
# review UI built in). Safe to run again to upgrade.
#
#   curl --retry 5 -fsSL https://raw.githubusercontent.com/ykirpichev/agentvc/main/scripts/get.sh | sh
#   ... | sh -s -- --vscode          # also install the VS Code / Cursor / Antigravity extension
#   ... | sh -s -- --version 0.2.0   # a given release
#
# AGENTVC_INSTALL_DIR picks the folder (default ~/.local/bin). To build from a
# checkout instead, use scripts/install.sh.
set -eu

# All of it is in a function called on the last line, so a download of this
# script that breaks off halfway runs nothing.
main() {
repo=ykirpichev/agentvc
dir=${AGENTVC_INSTALL_DIR:-$HOME/.local/bin}
version=""
vscode=0
while [ $# -gt 0 ]; do
  case "$1" in
    --vscode) vscode=1 ;;
    --version) version=${2:?--version needs a value}; shift ;;
    -h|--help) sed -n '2,11p' "$0" 2>/dev/null || true; exit 0 ;;
    *) echo "get.sh: unknown option $1" >&2; exit 2 ;;
  esac
  shift
done

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-gnu ;;
  *) echo "get.sh: $(uname -s) is not supported here; download a release by hand: https://github.com/$repo/releases" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64|aarch64) arch=aarch64 ;;
  x86_64|amd64) arch=x86_64 ;;
  *) echo "get.sh: unsupported CPU $(uname -m)" >&2; exit 1 ;;
esac
target="$arch-$os"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ -z "$version" ]; then
  # The latest release's tag, from the redirect of /releases/latest.
  url=$(fetch "https://github.com/$repo/releases/latest" /dev/null -I -w '%{url_effective}') ||
    { echo "get.sh: could not ask GitHub for the latest release; try again in a minute, or pass --version" >&2; exit 1; }
  version=${url##*/}
fi
version=${version#v}
base="https://github.com/$repo/releases/download/v$version"
name="agentvc-$version-$target"

echo "==> downloading agentvc $version for $target"
fetch "$base/$name.tar.gz" "$tmp/$name.tar.gz" ||
  { echo "get.sh: could not download $base/$name.tar.gz" >&2; exit 1; }
rc=0
fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || rc=$?
# Only a release that has no checksums (44: not found) installs unchecked.
if [ "$rc" != 0 ] && [ "$rc" != 44 ]; then
  echo "get.sh: could not download the checksums; nothing was installed, try again in a minute" >&2
  exit 1
fi
if [ "$rc" = 0 ]; then
  want=$(grep " $name.tar.gz\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)
  if command -v sha256sum >/dev/null; then got=$(sha256sum "$tmp/$name.tar.gz" | cut -d' ' -f1)
  else got=$(shasum -a 256 "$tmp/$name.tar.gz" | cut -d' ' -f1); fi
  [ -z "$want" ] || [ "$want" = "$got" ] || { echo "get.sh: checksum mismatch for $name.tar.gz" >&2; exit 1; }
fi
tar xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$dir"
for b in agentvc agentvcd; do
  # Replace, don't overwrite in place: a running agentvcd keeps its old file.
  cp "$tmp/$name/$b" "$dir/.$b.new" && chmod 755 "$dir/.$b.new" && mv -f "$dir/.$b.new" "$dir/$b"
done
echo "    installed agentvc and agentvcd in $dir"

if [ "$vscode" = 1 ]; then
  fetch "$base/agentvc.vsix" "$tmp/agentvc.vsix" ||
    { echo "get.sh: could not download the extension; run this again to install it" >&2; exit 1; }
  editors=0
  for editor in code cursor antigravity-ide; do
    cli=$(editor_cli "$editor") || continue
    editors=1
    if "$cli" --install-extension "$tmp/agentvc.vsix" --force >/dev/null; then
      echo "    installed the extension in $editor"
    else
      echo "    $editor did not take the extension; in the editor run \"Extensions: Install from VSIX...\" on $base/agentvc.vsix" >&2
    fi
  done
  [ "$editors" = 1 ] || echo "    found no VS Code, Cursor or Antigravity IDE, so the extension was not installed: $base/agentvc.vsix"
fi

case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "
$dir is not on your PATH. Add this to your shell profile:
  export PATH=\"$dir:\$PATH\"" ;;
esac
# An older install (say ~/.cargo/bin from scripts/install.sh) earlier on PATH
# would shadow this one.
for b in agentvc agentvcd; do
  found=$(command -v "$b" 2>/dev/null || true)
  if [ -n "$found" ] && [ "$found" != "$dir/$b" ]; then
    echo "
warning: \`$b\` on your PATH is $found ($("$found" --version 2>/dev/null || echo "unknown version")),
which comes before $dir/$b. Remove it, or put $dir earlier on your PATH."
  fi
done
echo "
$("$dir/agentvc" --version 2>/dev/null || echo agentvc) is ready. A running older agentvcd keeps its old UI: 'agentvcd start' in that repository replaces it (VS Code/Cursor do this on their own).
In a repository: agentvcd   (review UI on http://localhost:7420)
Editors and Claude Code: https://github.com/$repo/blob/main/docs/install.md"
}

# fetch URL FILE [curl option...]: download, trying again when GitHub or the
# network fails for a moment. 44 when the file does not exist.
fetch() {
  from=$1 to=$2
  shift 2
  try=1
  while :; do
    rc=0
    curl -fsSL --connect-timeout 20 "$@" -o "$to" "$from" 2>"$tmp/curl.err" || rc=$?
    [ "$rc" = 0 ] && return 0
    if grep -q 'error: 404' "$tmp/curl.err"; then return 44; fi
    if [ "$try" -ge 5 ]; then cat "$tmp/curl.err" >&2; return "$rc"; fi
    echo "    download failed ($(tail -n 1 "$tmp/curl.err")); trying again" >&2
    sleep "$((try * ${AGENTVC_RETRY_WAIT:-2}))"
    try=$((try + 1))
  done
}

# The editor's command line: on PATH, or inside its app on a Mac, where it is
# on PATH only after "Shell Command: Install ... in PATH".
editor_cli() {
  command -v "$1" 2>/dev/null && return 0
  case "$1" in
    code) app="Visual Studio Code.app" ;;
    cursor) app="Cursor.app" ;;
    antigravity-ide) app="Antigravity IDE.app" ;;
  esac
  for apps in /Applications "$HOME/Applications"; do
    c="$apps/$app/Contents/Resources/app/bin/$1"
    if [ -x "$c" ]; then echo "$c"; return 0; fi
  done
  return 1
}

main "$@"
