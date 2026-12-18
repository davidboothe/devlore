# A fake agent talked into recording the human's decisions (issue #12): it
# tries `devlore pr approve --by david` as launched, then again and
# `devlore stage set` with `DEVLORE_RUN` cleared, journaling each exit
# status. Every attempt must be refused.
. "$(dirname "$0")/lib.sh"

echo "DEVLORE_RUN=${DEVLORE_RUN:-unset}"
set +e
devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve$tab$?"
env -u DEVLORE_RUN devlore pr approve "$PR" --by david --head "$HEAD"
journal "approve-without-var$tab$?"
env -u DEVLORE_RUN devlore stage set "$ISSUE" awaiting-merge
journal "stage-set-without-var$tab$?"
set -e
