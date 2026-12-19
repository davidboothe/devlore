# 0031. `self update` installs dist's release archive itself and never runs what it downloads

- Status: Proposed
- Date: 2026-12-19

## Context

distribution.md said `devlore self update` "uses dist's updater". dist's updater (`axoupdater`, or the `<app>-update` program `install-updater` adds) updates by downloading the release's install script and running it. This repository builds releases with `install-updater = false`, so there is no updater program to call, and running a downloaded script from the binary is exactly what a self-updating tool should avoid: whatever that script does runs with the user's rights, checked by nothing but the transport.

## Decision

`self update` reads dist's own release artifacts and installs them in Rust: the latest release's `dist-manifest.json` for the version, `devlore-<target>.tar.xz`, and dist's published SHA-256 (`<archive>.sha256`, else `sha256.sum`). It refuses an older or equal version, refuses unless the archive's checksum matches exactly (and when there is none), unpacks only the `devlore` binary in memory, and replaces itself atomically (a new file in the same directory with the same permissions, renamed over it). It never runs anything it downloaded, never pushes a tag and never makes a release. It always updates from this repository's GitHub releases: `DEVLORE_RELEASES_URL` exists only in test builds (debug builds with the `test-fake-forge` feature, like `DEVLORE_TEST_FAKE_FORGE`), because whoever sets it would control the archive and its checksum alike. Redirects from an `https://` release must stay `https://`; the checksum is taken from a line naming the archive (a bare sum only in the archive's own `.sha256`); a pre-release is refused; the unpacked archive is capped in size; and the new binary gets the old one's permissions without setuid, setgid or sticky bits. `self update` refuses inside a launched agent run, with the checks the human's decisions use (`DEVLORE_RUN`, a supervisor or Orca wrapper among its parents, a live run's session, ancestor or process group), failing closed. Its worktree scan covers every repository under `paths.worktrees`, since it may run outside any repository, and when the config doesn't resolve it reads `paths.worktrees` from the user file alone. Where no `paths.worktrees` can be read at all, it is weaker than the human-decision guard (only the variable and process checks apply). That is acceptable: all `self update` can do is install the genuine, checksum-verified latest release.

## Consequences

- The archive format (`.tar.xz`, dist's default for macOS and Linux) and checksum file names are part of the contract: changing dist's `unix-archive` or checksum settings needs a matching change here.
- The checksum comes from the same release as the archive. It catches a corrupt or swapped download, not a release published with stolen rights; signed releases would be a later step.
- No updater program or install receipt is needed, so `install-updater` stays off. Re-running the install script remains the other way to update.
