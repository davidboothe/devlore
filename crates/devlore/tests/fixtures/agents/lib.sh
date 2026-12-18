# Sourced by every fake agent (issue #12, AC10 and AC11). A fake agent is
# started by `devlore run start` the way a real one is: in the issue's
# worktree, with the prompt on stdin (the role's text, a `---` line, a
# lead-in line, then the `next` action as one line of JSON, last).
#
# It journals its run to `$FAKE_AGENT_JOURNAL`, one tab-separated line per
# event, so the test can check where it ran and that no two runs
# overlapped:
#
#   start <role> <mode> <pwd> <worktree top level> <git dir>
#   overlap <role> <mode>     (another fake agent was still running)
#   end <role> <mode> <exit status>
#
# POSIX sh and sed only: the tests run on Linux and macOS.

set -eu

: "${FAKE_AGENT_JOURNAL:?FAKE_AGENT_JOURNAL names the journal file}"
FILES=$(cd "$(dirname "$0")/files" && pwd)
ACTION=$(tail -n 1)

# field <key>: a scalar of the action, e.g. `field pr` or `field head`.
field() {
    printf '%s\n' "$ACTION" |
        sed -n "s/.*\"$1\": *\"\{0,1\}\([^\", }]*\)\"\{0,1\} *[,}].*/\1/p"
}

# has_finding <id>: the action lists finding <id>.
has_finding() {
    case "$ACTION" in
    *"\"findings\": ["*"\"$1\""*) return 0 ;;
    *) return 1 ;;
    esac
}

journal() {
    printf '%s\n' "$1" >>"$FAKE_AGENT_JOURNAL"
}

ROLE=$(field role)
MODE=$(field mode)
MODE=${MODE:--}
ISSUE=$(field issue)
PR=$(field pr)
HEAD=$(field head)

tab=$(printf '\t')
if ! mkdir "$FAKE_AGENT_JOURNAL.running" 2>/dev/null; then
    journal "overlap$tab$ROLE$tab$MODE"
fi
journal "start$tab$ROLE$tab$MODE$tab$(pwd -P)$tab$(git rev-parse --show-toplevel)$tab$(git rev-parse --absolute-git-dir)"
finish() {
    status=$?
    journal "end$tab$ROLE$tab$MODE$tab$status"
    rmdir "$FAKE_AGENT_JOURNAL.running" 2>/dev/null || true
    exit "$status"
}
trap finish EXIT
echo "fake $ROLE ($MODE) on #$ISSUE in $(pwd -P)"
