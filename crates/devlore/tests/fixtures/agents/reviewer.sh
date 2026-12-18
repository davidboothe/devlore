# The fake reviewer: the full review's three findings, then two fix checks
# (R1.2 fails the first), as the Typical review history has it.
. "$(dirname "$0")/lib.sh"

case "$MODE" in
full)
    devlore review submit "$PR" --head "$HEAD" --findings "$FILES/findings.json"
    ;;
fix-check)
    if has_finding R1.1; then
        devlore fixcheck submit "$PR" --head "$HEAD" --file "$FILES/fixcheck-1.json"
    else
        devlore fixcheck submit "$PR" --head "$HEAD" --file "$FILES/fixcheck-2.json"
    fi
    ;;
*)
    echo "the Typical review never asks the reviewer for mode $MODE" >&2
    exit 1
    ;;
esac
