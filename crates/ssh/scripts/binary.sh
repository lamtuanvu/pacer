hash="$1"; action="$2"
[[ "$hash" =~ ^[a-f0-9]{64}$ ]] || exit 1
umask 077
dir="$HOME/.pacer-remote/bin/$hash"
file="$dir/pacer"
checksum() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi; }
if [ "$action" = check ]; then
  [ -x "$file" ] && [ "$(checksum "$file" | cut -d ' ' -f 1)" = "$hash" ] || exit 1
else
  mkdir -p "$dir" || exit 1
  chmod 700 "$HOME/.pacer-remote" "$HOME/.pacer-remote/bin" "$dir" || exit 1
  tmp=$(mktemp "$dir/upload.XXXXXX") || exit 1
  trap 'rm -f "$tmp"' EXIT
  # Decode portably on GNU and BSD hosts.
  if base64 --help 2>&1 | grep -q -- --decode; then base64 --decode > "$tmp"; else base64 -D > "$tmp"; fi
  [ "$(checksum "$tmp" | cut -d ' ' -f 1)" = "$hash" ] || { echo 'remote binary hash mismatch' >&2; exit 1; }
  chmod 700 "$tmp" && mv -f "$tmp" "$file" || exit 1
fi
printf '%s\n' "$file"