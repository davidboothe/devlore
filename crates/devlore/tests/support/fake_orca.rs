//! A fake `orca` CLI for tests (issue #15; forge.md, "Testing"): a shell
//! script that appends each call's arguments to `calls.log` (one call per
//! line, arguments separated by `\x1f`) and answers as its `mode` file
//! says:
//!
//! - `answering` (the default): `status` says `{"ok":true}`, `terminal
//!   open` gives terminal `t-7`, `terminal show` prints the `terminal`
//!   file (default: exists and running), anything else `{}`;
//! - `silent`: sleeps far past any timeout;
//! - `failing`: exits 1 with a message on stderr;
//! - `failing-calls`: answers `status`, fails everything else;
//! - `no-terminals`: answers, but fails `terminal open`;
//! - `mute`: exits 0 and prints nothing (not an answer);
//! - `silent-calls`: answers `status`, never answers anything else;
//! - `vanish`: answers `status`, then makes itself impossible to run;
//! - `silent-open`: `terminal open` starts the command (with
//!   `run_terminals`) but never answers.
//!
//! With [`FakeOrca::run_terminals`], `terminal open` also runs the command
//! after `--` in the background, as a terminal would, with a few token
//! variables set the way an Orca app started from a shell might have them,
//! so tests can check what the agent inherits.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const SEP: char = '\u{1f}';

/// Token values the fake's "terminal" environment carries.
pub const HUMAN_SECRET: &str = "human-Secret-Tok3n";
pub const REVIEWER_SECRET: &str = "reviewer-Secret-Tok3n";
pub const AGENT_SECRET: &str = "agent-Tok3n";

const SCRIPT: &str = r#"#!/bin/sh
dir="$(cd "$(dirname "$0")" && pwd)"
{
  printf 'orca'
  for a in "$@"; do printf '\037%s' "$a"; done
  printf '\n'
} >> "$dir/calls.log"
# Whether the run record existed when Orca was asked to open a terminal.
if [ "$1 $2" = "terminal open" ]; then
  cwd=
  for a in "$@"; do case "$a" in --cwd=*) cwd="${a#--cwd=}" ;; esac; done
  gd="$(git -C "$cwd" rev-parse --absolute-git-dir 2>/dev/null)"
  if [ -n "$gd" ] && [ -f "$gd/devlore/run.json" ]; then
    echo yes > "$dir/record-at-open"
  else
    echo no > "$dir/record-at-open"
  fi
fi
mode="$(cat "$dir/mode" 2>/dev/null || echo answering)"
case "$mode" in
  silent) exec sleep 60 ;;
  failing) echo "orca: the app refused the call" >&2; exit 1 ;;
  failing-calls)
    if [ "$1" != status ]; then echo "orca: the app refused the call" >&2; exit 1; fi ;;
  no-terminals)
    if [ "$1 $2" = "terminal open" ]; then echo "orca: no terminal for you" >&2; exit 1; fi ;;
  mute) exit 0 ;;
  silent-calls)
    if [ "$1" != status ]; then exec sleep 60; fi ;;
  vanish)
    # Answers `status`, then can't be run any more.
    if [ "$1" = status ]; then chmod -x "$0"; echo '{"ok":true}'; exit 0; fi ;;
esac
# `silent-open`: `terminal open` starts the terminal's command (with
# run-terminals) but never answers.
if [ "$mode" = silent-open ] && [ "$1 $2" = "terminal open" ]; then
  if [ -f "$dir/run-terminals" ]; then
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
    shift
    ( "$@" > "$dir/terminal.out" 2>&1 < /dev/null & )
  fi
  exec sleep 60
fi
case "$mode" in
  *) ;;
esac
case "$1 $2" in
  "status --json") echo '{"ok":true}' ;;
  "terminal open")
    if [ -f "$dir/run-terminals" ]; then
      while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
      shift
      (
        export DEVLORE_TOKEN_HUMAN=human-Secret-Tok3n GH_TOKEN=human-Secret-Tok3n
        export DEVLORE_TOKEN_REVIEWER=reviewer-Secret-Tok3n DEVLORE_TOKEN_AGENT=agent-Tok3n
        "$@" > "$dir/terminal.out" 2>&1 < /dev/null &
      )
    fi
    echo '{"terminal":"t-7"}' ;;
  "terminal show") cat "$dir/terminal" 2>/dev/null || echo '{"exists":true,"running":true}' ;;
  *) echo '{}' ;;
esac
"#;

pub struct FakeOrca {
    dir: PathBuf,
}

impl FakeOrca {
    /// The fake, in `dir` (created), answering.
    pub fn new(dir: &Path) -> Self {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("orca");
        fs::write(&path, SCRIPT).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        FakeOrca {
            dir: dir.to_path_buf(),
        }
    }

    /// The `orca` program.
    pub fn program(&self) -> PathBuf {
        self.dir.join("orca")
    }

    /// The directory to put on `PATH`.
    pub fn bin(&self) -> &Path {
        &self.dir
    }

    pub fn set_mode(&self, mode: &str) {
        fs::write(self.dir.join("mode"), mode).unwrap();
    }

    /// What `terminal show` answers.
    pub fn set_terminal(&self, exists: bool, running: bool) {
        fs::write(
            self.dir.join("terminal"),
            format!("{{\"exists\":{exists},\"running\":{running}}}\n"),
        )
        .unwrap();
    }

    /// `terminal open` runs its command, as a terminal would.
    pub fn run_terminals(&self) {
        fs::write(self.dir.join("run-terminals"), "").unwrap();
    }

    /// Whether the run record existed at the last `terminal open`.
    pub fn record_at_open(&self) -> Option<bool> {
        fs::read_to_string(self.dir.join("record-at-open"))
            .ok()
            .map(|t| t.trim() == "yes")
    }

    /// What the "terminal" printed.
    pub fn terminal_output(&self) -> String {
        fs::read_to_string(self.dir.join("terminal.out")).unwrap_or_default()
    }

    /// Every call so far, each as its arguments (after `orca`).
    pub fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split(SEP).skip(1).map(str::to_string).collect())
            .collect()
    }

    /// The calls whose first two arguments are `a b` (`terminal open`).
    pub fn calls_to(&self, a: &str, b: &str) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|c| c.len() >= 2 && c[0] == a && c[1] == b)
            .collect()
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(self.dir.join("calls.log"));
    }
}
