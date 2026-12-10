home="${1:-$HOME/.codex}"
case "$home" in '~/'*) home="$HOME/${home#??}" ;; esac
[ -d "$home/sessions" ] || exit 0
while IFS= read -r -d '' file; do
  mtime=$(stat -c %Y "$file" 2>/dev/null) || mtime=$(stat -f %m "$file") || continue
  printf '%s %s\n' "$mtime" "$file"
done < <(find "$home/sessions" -type f -name 'rollout-*.jsonl' -print0) |
sort -rn | head -n 15 | while read -r mtime file; do
  tail -c 4000000 "$file" | while IFS= read -r line; do
    case "$line" in *'"rate_limits"'*) printf '%s\n' "$line";; esac
  done || true
done