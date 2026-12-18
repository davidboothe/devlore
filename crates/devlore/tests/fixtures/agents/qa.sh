# The fake QA: passes at the head it was given.
. "$(dirname "$0")/lib.sh"

devlore qa submit "$PR" --head "$HEAD" --verdict pass --notes "$FILES/qa.md"
