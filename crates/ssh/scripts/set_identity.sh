path="$1"
case "$path" in '~/'*) path="$HOME/${path#??}" ;; esac
git -C "$path" config --local user.name "$2" && git -C "$path" config --local user.email "$3"