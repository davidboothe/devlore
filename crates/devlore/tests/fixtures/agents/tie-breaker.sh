# The fake tie-breaker: rules every disputed finding it was given `fix`.
# The Typical review has no dispute, so it is configured but never runs.
. "$(dirname "$0")/lib.sh"

rulings=$(printf '%s\n' "$ACTION" | sed -n 's/.*"findings": \[\([^]]*\)\].*/\1/p' |
    tr ',' '\n' | sed -n 's/.*"\([^"]*\)".*/{"id": "\1", "ruling": "fix", "reason": "The spec asks for it."}/p' |
    paste -s -d, -)
file=$(mktemp)
printf '{"rulings": [%s]}\n' "$rulings" >"$file"
devlore ruling submit "$PR" --file "$file"
rm -f "$file"
