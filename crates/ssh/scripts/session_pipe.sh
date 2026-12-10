# socket exec pipe: use the uploaded runtime, without extra host dependencies.
D="$1"
case "$D" in '~/'*) D="$HOME/${D#??}" ;; esac
binary=$(cat "$D/session.binary") || exit 1
if [ -f "$D/session.sock.path" ]; then path=$(cat "$D/session.sock.path"); else path="$D/session.sock"; fi
exec "$binary" _session "socket:$path"