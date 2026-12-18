# The fake agent of issue #14's milestone tests: every role. Started by the
# milestone runner the way a real agent is (`devlore run supervise`, in the
# worktree, the prompt on stdin with the action as JSON last).
#
# It journals one tab-separated line when it starts and one when it ends to
# `$FAKE_AGENT_JOURNAL`:
#
#   start <role> <mode> <issue> <upstream> <branch>
#   end <role> <mode> <issue> <exit status>
#
# The sequencer submits `$FAKE_DEPS` with `devlore milestone deps submit`.
# Every other role stays live until `$FAKE_RELEASE` exists (at most a
# minute), so the tests can see runs live side by side.
#
# POSIX sh and sed only: the tests run on Linux and macOS.

set -eu

: "${FAKE_AGENT_JOURNAL:?FAKE_AGENT_JOURNAL names the journal file}"
ACTION=$(tail -n 1)

# field <key>: a scalar of the action, e.g. `field role`.
field() {
    printf '%s\n' "$ACTION" |
        sed -n "s/.*\"$1\": *\"\{0,1\}\([^\", }]*\)\"\{0,1\} *[,}].*/\1/p"
}

ROLE=$(field role)
MODE=$(field mode)
ISSUE=$(field issue)
UPSTREAM=$(field upstream)
MILESTONE=$(field milestone)
tab=$(printf '\t')
printf 'start%s%s%s%s%s%s%s%s%s%s\n' "$tab" "$ROLE" "$tab" "${MODE:--}" "$tab" "$ISSUE" \
    "$tab" "${UPSTREAM:--}" "$tab" "$(git rev-parse --abbrev-ref HEAD)" >>"$FAKE_AGENT_JOURNAL"
finish() {
    status=$?
    printf 'end%s%s%s%s%s%s%s%s\n' "$tab" "$ROLE" "$tab" "${MODE:--}" "$tab" "$ISSUE" \
        "$tab" "$status" >>"$FAKE_AGENT_JOURNAL"
    exit "$status"
}
trap finish EXIT
echo "fake $ROLE (${MODE:--}) on #$ISSUE"

case "$ROLE" in
sequencer)
    devlore milestone deps submit "$MILESTONE" --file "$FAKE_DEPS"
    ;;
*)
    i=0
    while [ ! -e "$FAKE_RELEASE" ] && [ "$i" -lt 600 ]; do
        sleep 0.1
        i=$((i + 1))
    done
    ;;
esac
