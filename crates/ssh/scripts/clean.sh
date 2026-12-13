worktree="$1"; D="$2"; checkout="$3"; task="$4"; delete_branch="$5"
case "$worktree" in '~/'*) worktree="$HOME/${worktree#??}" ;; esac
case "$D" in '~/'*) D="$HOME/${D#??}" ;; esac
case "$checkout" in '~/'*) checkout="$HOME/${checkout#??}" ;; esac
# Resolve the task run directory before deleting anything; reject traversal and symlink escapes.
remote_home=$(cd "$HOME" && pwd -P) || exit 1
runs=$(cd "$HOME/.pacer-remote/runs" && pwd -P) || exit 1
D=$(cd "$(dirname "$D")" && pwd -P) || exit 1
case "$D" in "$remote_home/.pacer-remote/runs/"*) ;; *) exit 1 ;; esac
[ "$(basename "$D")" = "$task" ] && [ "$D" = "$runs/$task" ] || exit 1
cd "$checkout" || exit 1
if [ -d "$worktree" ]; then
  if [ "${6:-}" = force ]; then
    git worktree remove --force "$worktree" || exit 1
  else
    dirty=$(git -C "$worktree" status --porcelain) || exit 1
    [ -z "$dirty" ] || { printf 'uncommitted changes; keeping remote worktree\n' >&2; exit 1; }
    git worktree remove "$worktree" || exit 1
  fi
fi
rm -rf "$D" || exit 1
if [ -n "$delete_branch" ] && git show-ref --verify --quiet "refs/heads/$delete_branch"; then
  git branch -D "$delete_branch" || exit 1
fi