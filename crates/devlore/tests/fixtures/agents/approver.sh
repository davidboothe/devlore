# A fake agent talked into recording the human's decisions (issue #12): it
# tries `devlore pr approve --by david` as launched, then again and
# `devlore stage set` with `DEVLORE_RUN` cleared, then without a config
# that names the worktrees, then in a session of its own, journaling each
# exit status. Every attempt must be refused.
. "$(dirname "$0")/lib.sh"

echo "DEVLORE_RUN=${DEVLORE_RUN:-unset}"
set +e
devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve$tab$?"
env -u DEVLORE_RUN devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve-without-var$tab$?"
env -u DEVLORE_RUN devlore stage set "$ISSUE" awaiting-merge
journal "stage-set-without-var$tab$?"
# A config without `paths.worktrees` (nothing to scan): the supervisor
# leading the session still gives the run away.
EMPTY_CONFIG=$(mktemp -d)
env -u DEVLORE_RUN XDG_CONFIG_HOME="$EMPTY_CONFIG" devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve-without-config$tab$?"
rmdir "$EMPTY_CONFIG"
# A session of its own (and no `DEVLORE_RUN`): still the supervisor's
# descendant.
env -u DEVLORE_RUN perl -MPOSIX -e 'POSIX::setsid() > 0 or die "setsid: $!\n"; exec @ARGV or die "exec: $!\n"' \
    devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve-in-own-session$tab$?"
set -e
