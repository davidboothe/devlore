# The fake drift checker: the approved spec drifted a little (Typical
# review: minor).
. "$(dirname "$0")/lib.sh"

devlore drift submit "$ISSUE" --verdict minor --notes "$FILES/drift.md"
