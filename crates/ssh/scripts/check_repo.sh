path="$1"; shift
case "$path" in '~/'*) path="$HOME/${path#??}" ;; esac
case "$1" in
  home) test -d "$path" ;;
  clone) [ ! -e "$path" ] && [ ! -L "$path" ] || exit 1; git clone -- "$2" "$path" ;;
  *)
    if [ ! -d "$path" ]; then printf 'exists=0\n'; exit 0; fi
    printf 'exists=1\n'
    git -C "$path" rev-parse --show-toplevel >/dev/null 2>&1 || exit 0
    printf 'git=1\n'
    printf 'origin=%s\n' "$(git -C "$path" remote get-url origin 2>/dev/null)"
    printf 'name=%s\n' "$(git -C "$path" config --local user.name)"
    printf 'email=%s\n' "$(git -C "$path" config --local user.email)"
    ;;
esac