---
name: devlore-milestone
description: "Run a milestone of issues through devlore: build each issue in order of its blockers, merge each into the milestone branch, then hand the milestone PR to the human. Use it to start, run or finish a milestone."
---

# Running a milestone with devlore

This version of devlore can't run milestones yet: the `devlore milestone` commands come in a later release.

Don't try to run a milestone some other way. Tell the human that milestones need a newer devlore, and offer to build the milestone's issues one at a time with the `devlore-build` skill instead (`devlore skill load build`), in the order their blockers allow.
