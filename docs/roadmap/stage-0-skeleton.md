# Stage 0: workspace skeleton, CI and release

## Goal

A `devlore` binary that builds, tests and releases before any workflow logic exists, so every later stage only adds code. After this stage, pushing a version tag produces a GitHub Release that installs with one `curl` command on all four v1 targets.

## Decisions

- **Workspace layout as in distribution.md**: `crates/devlore` (binary), `crates/devlore-core` (pure logic), `crates/devlore-forge`, `crates/devlore-launch`, and `content/` for skills, roles and presets.
- **Releases with `dist`** (ADR 0015), on a `v*` tag, for macOS arm64 and x86-64 and Linux x86-64 and arm64 (ADR 0024).
- **`content/` is embedded with `rust-embed`.** A debug build reads it from disk instead, so editing a skill doesn't need a rebuild (distribution.md). (proposed) An environment variable, `DEVLORE_CONTENT_DIR`, points any build at a directory on disk, so `cli` tests can use fixture content.
- **The version string includes the git commit** (proposed): `devlore 0.0.1 (3f2a9c1 2026-12-20)`, so bug reports name an exact build.
- **The "no I/O in core" rule is enforced by a test, not by review** (proposed). A test reads `cargo metadata` and fails if `devlore-core` depends on `reqwest`, `keyring`, `fs4` or any crate in a deny list.
- **CI on every PR:** `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, on Linux and macOS.
- **The first command group is `skill show`** (proposed): it reads `content/skills/hello/SKILL.md`, a placeholder that proves embedding works end to end. The placeholder is deleted in stage 3.

## Constraints

- Builds with stable Rust only.
- Dual licence: both licence files are included in each release archive (ADR 0025).
- No network access at build time beyond crates.io.

## Visuals

`devlore --version`:

```
$ devlore --version
devlore 0.0.1 (3f2a9c1 2026-12-20)
```

`devlore --help` at the end of stage 0:

```
$ devlore --help
Take work from an idea to a merged pull request

Usage: devlore <COMMAND>

Commands:
  skill  Show bundled skills
  help   Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
```

An unknown command:

```
$ devlore frobnicate
error: unrecognized subcommand 'frobnicate'

Usage: devlore <COMMAND>

For more information, try '--help'.
$ echo $?
2
```

The install, as a user sees it:

```
$ curl -LsSf https://github.com/davidboothe/devlore/releases/latest/download/devlore-installer.sh | sh
downloading devlore 0.0.1 x86_64-unknown-linux-gnu
installing to /home/me/.cargo/bin
  devlore
everything's installed!
```

## Diagrams

How the crates depend on each other (AC3):

```mermaid
flowchart BT
  core["devlore-core<br/>pure: no network, no fs, no clock"]
  forge["devlore-forge<br/>reqwest, keyring"] --> core
  launch["devlore-launch<br/>processes, fs4"] --> core
  bin["devlore (binary)<br/>clap, rust-embed"] --> core
  bin --> forge
  bin --> launch
  content[("content/<br/>skills, roles, presets")] -. embedded .-> bin
```

How content is found (AC4, AC5):

```mermaid
flowchart TD
  A[Command needs content file] --> B{DEVLORE_CONTENT_DIR set?}
  B -- yes --> C[Read from that directory]
  B -- no --> D{Debug build?}
  D -- yes --> E["Read from repo content/ on disk"]
  D -- no --> F[Read from the embedded copy]
  C & E & F --> G{File exists?}
  G -- yes --> H[Return it]
  G -- no --> I["Error naming the path, exit 1"]
```

CI and release (AC6, AC7):

```mermaid
flowchart LR
  PR[Pull request] --> CI
  subgraph CI["CI: Linux and macOS"]
    fmt[fmt --check] --> clippy["clippy -D warnings"] --> test[cargo test]
  end
  Tag["Push tag v0.0.x"] --> dist[dist workflow]
  dist --> b1[aarch64-apple-darwin]
  dist --> b2[x86_64-apple-darwin]
  dist --> b3[x86_64-unknown-linux-gnu]
  dist --> b4[aarch64-unknown-linux-gnu]
  b1 & b2 & b3 & b4 --> Rel["GitHub Release: archives, checksums, installer"]
```

## Behavior and acceptance criteria

### Binary

**AC1.** *(cli)*
- GIVEN a build from a commit
- WHEN `devlore --version` runs
- THEN it prints `devlore <crate version> (<short sha> <commit date>)` and exits 0

**AC2.** *(cli)*
- GIVEN any build
- WHEN `devlore` runs with an unknown subcommand
- THEN it prints the error and usage shown in Visuals to stderr and exits 2

### Crate boundaries

**AC3.** *(unit)*
- GIVEN the workspace's `cargo metadata`
- WHEN the boundary test runs
- THEN it fails if `devlore-core`'s dependency tree contains any crate on the deny list (`reqwest`, `hyper`, `keyring`, `fs4`, `rust-embed`, `tokio`), and names the crate and the path to it

### Embedded content

**AC4.** *(cli)*
- GIVEN a release build and no `content/` directory next to it
- WHEN `devlore skill show hello` runs
- THEN it prints the embedded placeholder skill

**AC5.** *(cli)*
- GIVEN `DEVLORE_CONTENT_DIR` pointing at a directory whose `skills/hello/SKILL.md` says `fixture`
- WHEN `devlore skill show hello` runs
- THEN it prints `fixture`
- AND `devlore skill show missing` exits 1 with `error: no skill named 'missing'`

### CI and release

**AC6.** *(live)*
- GIVEN a pull request that fails `cargo fmt --check` or has a clippy warning
- WHEN CI runs
- THEN the check fails on both Linux and macOS

**AC7.** *(live)*
- GIVEN a pushed tag `v0.0.1`
- WHEN the release workflow finishes
- THEN the GitHub Release has an archive per target, each holding the binary, `LICENSE-MIT` and `LICENSE-APACHE`; a checksum file; and `devlore-installer.sh`
- AND the installer on Linux x86-64 installs a binary whose `--version` starts with `devlore 0.0.1`

## Data scenarios

None: this stage has no domain data. The only fixture is the `hello` placeholder skill.

## Out of scope and deferred

- `devlore self update`: stage 8.
- Windows, Homebrew tap.
- Any real command beyond `skill show`.

<details>
<summary>Original request</summary>

Stage 0, Skeleton: Cargo workspace with the 4 crates from distribution.md, CI, the `dist` release on a tag, `content/` embedding, `--version`. Done when a tagged `v0.0.1` installs with the curl script.

</details>
