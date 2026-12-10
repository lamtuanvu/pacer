#!/bin/sh
# pacer installer. Downloads the one release executable for this OS and CPU, verifies its
# SHA-256 checksum against the release's SHA256SUMS, and installs it atomically.
#
#   sh install.sh [--service]
#     --service            after installing, run `pacer service install` to register the
#                          background service. Refused when HOME is not the account's own
#                          home (a sandbox must never register the real service).
#
#   PACER_RELEASE_BASE     optional release root override, e.g.
#                          file:///path/to/pacer/dist/release   or   https://host/pacer/releases
#   PACER_INSTALL_VERSION  version to install (default: the "version" in <base>/latest.json)
#   PACER_INSTALL_CHANNEL  stable (default) or nightly: nightly also reads cli-nightly.json
#                          and installs the newer of it and latest.json.
#                          PACER_INSTALL_VERSION wins over the channel.
#   PACER_INSTALL_DIR      install directory (default: $HOME/.local/bin)
#   PACER_INSTALL_TOOLS_DIR  directory holding the macOS `security` and `codesign` tools
#                          (default: /usr/bin). A test seam; leave it alone.
#
# Layout under the base: latest.json, [cli-nightly.json,] <version>/SHA256SUMS, <version>/pacer-<os>-<arch>.
#
# Integrity: the checksum comes from the same origin as the binary, so it catches a corrupt or
# partial download but not a compromised release host. Once installed, `pacer update` verifies a
# signature over SHA256SUMS. An old `pacer-core` file left by an earlier install is never read,
# run or changed here.
set -eu

say() { printf '%s\n' "$*"; }
die() { printf 'pacer install: %s\n' "$*" >&2; exit 1; }

# fetch <url> <dest>
fetch() {
  case $1 in
    file://*)
      src=${1#file://}
      [ -f "$src" ] || die "not found: $1"
      cp "$src" "$2" || die "cannot copy $1"
      ;;
    *)
      if command -v curl >/dev/null 2>&1; then
        curl --proto '=https,http,file' --proto-redir '=https' --max-redirs 5 -fsSL "$1" -o "$2" || die "download failed: $1"
      elif command -v wget >/dev/null 2>&1; then
        url=$1
        hops=0
        while :; do
          status=0
          wget --max-redirect=0 --server-response -q -O "$2" "$url" 2>"$tmp/headers" || status=$?
          location=$(sed -n 's/^[[:space:]]*[Ll]ocation:[[:space:]]*//p' "$tmp/headers" | sed 's/ [[]following[]]$//' | tr -d '\r' | head -n 1)
          [ -n "$location" ] || { [ "$status" = 0 ] || die "download failed: $url"; break; }
          [ "$hops" -lt 5 ] || die "redirect limit (5) exceeded: $1"
          case $location in
            https://*) url=$location ;;
            //*) url=https:$location ;;
            /*) case $url in
                  https://*) url=$(printf '%s' "$url" | sed 's#\(https://[^/]*\).*#\1#')$location ;;
                  *) die "redirect must target https://: $location" ;;
                esac ;;
            *) die "redirect must target https://: $location" ;;
          esac
          case $url in
            https://*@*) die "redirect must not contain user info: $url" ;;
          esac
          hops=$((hops + 1))
        done
      else
        die "need curl or wget to download $1"
      fi
      ;;
  esac
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d ' ' -f 1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d ' ' -f 1
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | sed 's/^.*= *//'
  else
    die "need sha256sum, shasum or openssl to verify the download"
  fi
}

want_service=0
for arg in "$@"; do
  case $arg in
    --service) want_service=1 ;;
    *) printf 'pacer install: unknown option: %s\nusage: sh install.sh [--service]\n' "$arg" >&2; exit 2 ;;
  esac
done

channel=${PACER_INSTALL_CHANNEL:-stable}
case $channel in
  stable | nightly) ;;
  *) printf 'pacer install: PACER_INSTALL_CHANNEL must be stable or nightly (got: %s)\n' "$channel" >&2; exit 2 ;;
esac

GITHUB_REPO=lamtuanvu/pacer
base=${PACER_RELEASE_BASE:-https://github.com/$GITHUB_REPO/releases}
case $base in
  *\?* | *\#*) die "PACER_RELEASE_BASE must not contain ? or # (got: $base)" ;;
esac
while :; do
  case $base in
    */) base=${base%/} ;;
    *) break ;;
  esac
done
case $base in
  *@*) die "PACER_RELEASE_BASE must not contain user info (got: $base)" ;;
esac
case $base in
  https://* | file://* | http://127.0.0.1 | http://127.0.0.1:* | http://127.0.0.1/* | http://localhost | http://localhost:* | http://localhost/*) ;;
  *) die "PACER_RELEASE_BASE must start with https://, file://, or http://127.0.0.1 / http://localhost (got: $base)" ;;
esac

latest=$base/latest.json
nightly_feed=$base/cli-nightly.json
if [ -z "${PACER_RELEASE_BASE:-}" ]; then
  latest=$base/latest/download/latest.json
  nightly_feed=https://raw.githubusercontent.com/$GITHUB_REPO/desktop-updates/cli-nightly.json
fi

s=$(uname -s)
case $s in
  Darwin) os=darwin ;;
  Linux) os=linux ;;
  *) die "unsupported OS: $s (pacer builds exist for macOS and Linux)" ;;
esac
m=$(uname -m)
case $m in
  x86_64 | amd64) arch=x64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) die "unsupported CPU: $m (pacer builds exist for x86_64 and arm64)" ;;
esac
# A shell running under Rosetta reports x86_64 on Apple Silicon: install the native build.
if [ "$os" = darwin ] && [ "$arch" = x64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
  arch=arm64
fi
if [ "$os" = linux ]; then
  for f in /lib/ld-musl-*; do
    if [ -e "$f" ]; then die "musl-based Linux (for example Alpine) is not supported yet"; fi
  done
fi

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t pacer)
trap 'command rm -rf "$tmp"' EXIT
trap 'exit 130' INT TERM

# feed_version <url> <dest>: the feed's "version" without a leading v; empty when the feed cannot be read.
feed_version() {
  ( fetch "$1" "$2" ) 2>"$tmp/feed.err" || { cat "$tmp/feed.err" >&2; return 0; }
  sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$2" | head -n 1 | sed 's/^v//'
}

# newer <a> <b>: the newer of a stable version and a nightly one, by semver precedence.
newer() {
  ca=${1%%[-+]*}
  cb=${2%%[-+]*}
  order=$(awk -v a="$ca" -v b="$cb" 'BEGIN { split(a, x, "."); split(b, y, "."); for (i = 1; i <= 3; i++) { if (x[i] + 0 > y[i] + 0) { print 1; exit } if (x[i] + 0 < y[i] + 0) { print -1; exit } } print 0 }')
  case $order in
    1) printf '%s\n' "$1" ;;
    -1) printf '%s\n' "$2" ;;
    # Equal cores: a release beats its own prerelease.
    *) case $1 in *-*) printf '%s\n' "$2" ;; *) printf '%s\n' "$1" ;; esac ;;
  esac
}

version=${PACER_INSTALL_VERSION:-}
if [ -z "$version" ] && [ "$channel" = nightly ]; then
  # Nightly installs take the newer of both feeds; a feed that fails leaves the other.
  stable_version=$(feed_version "$latest" "$tmp/latest.json")
  if ! printf '%s\n' "$stable_version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)([-+][0-9A-Za-z.+-]+)?$'; then
    printf 'pacer install: warning: could not read a version from %s\n' "$latest" >&2
    stable_version=
  fi
  nightly_version=$(feed_version "$nightly_feed" "$tmp/cli-nightly.json")
  if ! printf '%s\n' "$nightly_version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-nightly\.[1-9][0-9]{11}$'; then
    printf 'pacer install: warning: no valid nightly version in %s\n' "$nightly_feed" >&2
    nightly_version=
  fi
  if [ -n "$stable_version" ] && [ -n "$nightly_version" ]; then
    version=$(newer "$stable_version" "$nightly_version")
  else
    version=${nightly_version:-$stable_version}
  fi
  [ -n "$version" ] || die "could not read a version from $nightly_feed or $latest"
elif [ -z "$version" ]; then
  fetch "$latest" "$tmp/latest.json"
  version=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$tmp/latest.json" | head -n 1)
  [ -n "$version" ] || die "could not read a version from $latest"
fi
version=${version#v}
case $version in
  [0-9]*) ;;
  *) die "invalid version: $version" ;;
esac
case $version in
  *[!0-9A-Za-z.+-]*) die "invalid version: $version" ;;
esac

release=$base/$version
if [ -z "${PACER_RELEASE_BASE:-}" ]; then
  release=$base/download/v$version
fi
file=pacer-$os-$arch
fetch "$release/SHA256SUMS" "$tmp/SHA256SUMS"
expected=$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1; exit }' "$tmp/SHA256SUMS")
[ -n "$expected" ] || die "release $version has no build for $os-$arch"
fetch "$release/$file" "$tmp/$file"
actual=$(sha256 "$tmp/$file")
[ "$actual" = "$expected" ] || die "checksum mismatch for $file (expected $expected, got $actual); nothing was installed"

dir=${PACER_INSTALL_DIR:-}
if [ -z "$dir" ]; then
  [ -n "${HOME:-}" ] || die "HOME is not set; set PACER_INSTALL_DIR"
  dir=$HOME/.local/bin
fi
# Refuse anything that would write into the desktop app or, from a sandboxed HOME, into the
# account's real pacer files.
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
real_home() {
  user=$(id -un 2>/dev/null) || return 0
  if command -v getent >/dev/null 2>&1; then
    getent passwd "$user" 2>/dev/null | cut -d: -f6
  elif command -v dscl >/dev/null 2>&1; then
    dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory:[[:space:]]*//p'
  fi
}
# canon <dir>: absolute form of a directory that may not exist yet, symlinks resolved on the
# part that does.
canon() {
  d=$1
  case $d in /*) ;; *) d=$(pwd)/$d ;; esac
  tail_=
  while [ ! -d "$d" ]; do
    tail_=/${d##*/}$tail_
    d=${d%/*}
    [ -n "$d" ] || d=/
  done
  printf '%s%s\n' "$(cd "$d" && pwd -P)" "$tail_"
}
guard_dir=$(canon "$dir")
case $(lower "$guard_dir/") in
  /applications/pacer.app/*) die "$dir is inside the desktop app; the app updates itself. Nothing was installed" ;;
esac
account_home=$(real_home)
sandboxed=0
if [ -n "$account_home" ]; then
  account_home=$(canon "$account_home")
  home_now=$(canon "${HOME:-/nonexistent}")
  [ "$home_now" = "$account_home" ] || sandboxed=1
fi
if [ "$sandboxed" = 1 ]; then
  for guarded in "$account_home/.local/bin" "$account_home/.pacer"; do
    case "$guard_dir/" in
      "$guarded"/*) die "HOME is a sandbox but $dir is inside the account's real $guarded. Nothing was installed" ;;
    esac
  done
  case ${PACER_HOME:-} in
    "") ;;
    *) case "$(canon "$PACER_HOME")/" in
         "$account_home/.pacer"/*) die "HOME is a sandbox but PACER_HOME is the account's real $account_home/.pacer. Nothing was installed" ;;
       esac ;;
  esac
fi
if [ "$want_service" = 1 ]; then
  [ "$sandboxed" = 0 ] && [ -n "$account_home" ] || die "--service registers the real background service; it is refused when HOME is not the account's own home. Nothing was installed"
fi

mkdir -p "$dir" || die "cannot create $dir"
# Keep staging on the destination filesystem and use an exclusive temporary name.
stage=$(mktemp "$dir/.pacer.install.XXXXXX") || die "cannot stage in $dir"
cleanup() {
  command rm -f "$stage"
  command rm -rf "$tmp"
}
trap cleanup EXIT
cp "$tmp/$file" "$stage" || die "cannot write to $dir"
chmod 755 "$stage" || die "cannot prepare staged binary in $dir"
# Only sign the verified staged inode, before the smoke run and before the installed file changes.
if [ "$os" = darwin ]; then
  tools=${PACER_INSTALL_TOOLS_DIR:-/usr/bin}
  signing_hash=$( { [ -x "$tools/security" ] && "$tools/security" find-identity -v -p codesigning 2>/dev/null; } | sed -n 's/^[[:space:]]*[0-9][0-9]*)[[:space:]]*\([A-Fa-f0-9]\{40\}\)[[:space:]]*"pacer local code signing"[[:space:]]*$/\1/p' | head -n 1)
  if [ -n "$signing_hash" ]; then
    say "Signing staged binary as dev.pacer.cli; unlock the login keychain if macOS requests authorization."
    "$tools/codesign" -f -s "$signing_hash" -i dev.pacer.cli --options 0 \
      -r "=designated => identifier \"dev.pacer.cli\" and certificate leaf = H\"$signing_hash\"" "$stage" || die "cannot sign staged binary"
    "$tools/codesign" --verify --strict "$stage" || die "staged signature verification failed"
  fi
fi
installed=$("$stage" --version 2>/dev/null) || die "staged $dir/pacer does not run on this machine"
[ "$installed" = "pacer $version" ] || die "staged $dir/pacer reported '$installed', expected 'pacer $version'"
# One rename replaces the old binary atomically; nothing else is written.
mv -f "$stage" "$dir/pacer" || die "cannot replace $dir/pacer"
say "installed: $installed ($dir/pacer)"
case ":${PATH:-}:" in
  *":$dir:"*) ;;
  *)
    say ""
    say "note: $dir is not on your PATH. Add this line to your shell profile:"
    say "  export PATH=\"$dir:\$PATH\""
    ;;
esac
if [ "$want_service" = 1 ]; then
  say ""
  "$dir/pacer" service install || die "pacer is installed but 'pacer service install' failed; run it yourself"
fi
say ""
say "next steps:"
say "  pacer init    detect tools, write ~/.pacer/strategy.yaml and connect agents after asking"
