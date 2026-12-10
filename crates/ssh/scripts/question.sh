file="$1/.pacer-question"
[ -f "$file" ] || exit 0
[ "$(wc -c < "$file")" -le 4000 ] || { echo "question exceeds 1000 characters" >&2; exit 1; }
cat "$file"