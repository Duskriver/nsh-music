#!/usr/bin/env bash
# Installs the NSH CLI matching native/Cargo.lock's nsh-core, and adds it to GITHUB_PATH.
#
# When native/Cargo.lock takes nsh-core from crates.io, the matching release CLI (`vX.Y.Z`)
# is installed directly. When it pins nsh-core to a Git commit, the prebuilt nightly (or tag)
# CLI is used while that tag still points at the locked commit, otherwise the CLI is built
# from that commit.
#
# Runs on Linux, macOS and Windows (Git Bash) from the repository's root.
set -euo pipefail

repository=longbridge/nsh
lock_block="$(awk '{sub(/\r$/, "")} /^\[\[package\]\]$/{p=0} /^name = "nsh-core"$/{p=1} p{print} p && /^source = /{exit}' native/Cargo.lock)"
lock_version="$(printf '%s\n' "$lock_block" | sed -n 's/^version = "\(.*\)"$/\1/p')"
lock_source="$(printf '%s\n' "$lock_block" | sed -n 's/^source = "\(.*\)"$/\1/p')"

path_entry() {
  if command -v cygpath > /dev/null 2>&1; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
}

install_prebuilt() {
  local version="$1"
  echo "Installing the prebuilt NSH CLI of $version"
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
      NSH_VERSION="$version" pwsh -NoProfile -Command 'irm https://nsh.dev/install.ps1 | iex'
      path_entry "$LOCALAPPDATA/nsh/bin" >> "$GITHUB_PATH"
      ;;
    *)
      curl -fsSL https://nsh.dev/install.sh | NSH_VERSION="$version" sh
      echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      ;;
  esac
}

case "$lock_source" in
  registry+*)
    if [ -z "$lock_version" ]; then
      echo "::error::native/Cargo.lock has no version for nsh-core."
      exit 1
    fi
    echo "native/Cargo.lock: nsh-core $lock_version (crates.io)"
    install_prebuilt "v$lock_version"
    exit 0
    ;;
esac

locked="${lock_source##*#}"
tag="$(printf '%s' "$lock_source" | sed -n 's/.*[?&]tag=\([^&#]*\).*/\1/p')"
if [ -z "$tag" ]; then
  tag="nightly"
fi
if [ -z "$lock_source" ] || ! printf '%s' "$locked" | grep -Eq '^[0-9a-f]{40}$'; then
  echo "::error::native/Cargo.lock does not pin nsh-core to a crates.io version or Git commit ($lock_source)."
  exit 1
fi

# An annotated tag lists the commit it points at as `<tag>^{}`.
tagged="$(git ls-remote "https://github.com/$repository.git" "refs/tags/$tag" "refs/tags/$tag^{}" | tail -n 1 | cut -f1)"
echo "native/Cargo.lock: nsh-core at $locked (tag $tag, now at ${tagged:-unknown})"

if [ -n "$tagged" ] && [ "$tagged" = "$locked" ]; then
  install_prebuilt "$tag"
  exit 0
fi

source="${RUNNER_TEMP:-${TMPDIR:-target/agents/tmp}}/nsh-$locked"
echo "Building the NSH CLI from $locked in $source"
if [ ! -e "$source/.git" ]; then
  git init -q "$source"
  git -C "$source" remote add origin "https://github.com/$repository.git"
fi
git -C "$source" fetch -q --depth 1 origin "$locked"
git -C "$source" checkout -q --detach FETCH_HEAD
(cd "$source" && cargo build --release --locked -p nsh-cli)
target="${CARGO_TARGET_DIR:-target}"
case "$target" in
  /*) ;;
  *) target="$source/$target" ;;
esac
path_entry "$target/release" >> "$GITHUB_PATH"
