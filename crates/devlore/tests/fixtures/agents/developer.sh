# The fake developer: builds, answers the review and fixes, committing in
# its worktree and pushing to the fake forge (`devlore fake-forge push`,
# the test-only stand-in for `git push`) as the Typical review history has
# it.
. "$(dirname "$0")/lib.sh"

# commit <message>: commits everything in the worktree, then pushes.
commit() {
    git add -A
    git commit --quiet -m "$1"
    devlore fake-forge push
}

case "$MODE" in
build)
    mkdir -p app
    i=1
    while [ "$i" -le 100 ]; do
        echo "// export.ts line $i"
        i=$((i + 1))
    done >app/export.ts
    i=1
    while [ "$i" -le 20 ]; do
        echo "// zip.ts line $i"
        i=$((i + 1))
    done >app/zip.ts
    commit "Export a campaign as a zip"
    devlore pr open "$ISSUE"
    ;;
respond)
    echo "export const entryName = (post) => post.slug;" >>app/export.ts
    echo "export const emptyZip = () => new Zip();" >>app/export.ts
    commit "Use slugs; handle empty campaigns"
    devlore review respond "$PR" --file "$FILES/respond.json"
    ;;
fix)
    echo "export const zeroPosts = (posts) => posts.length === 0;" >>app/export.ts
    commit "Handle campaigns with zero posts"
    devlore review respond "$PR" --file "$FILES/fix.json"
    ;;
*)
    echo "the Typical review never asks the developer for mode $MODE" >&2
    exit 1
    ;;
esac
