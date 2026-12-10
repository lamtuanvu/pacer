cd "$1" || exit 1
branch="$3"
case "$branch" in pacer/*) ;; *) branch="pacer/$branch" ;; esac
git bundle create - "$2..$branch"