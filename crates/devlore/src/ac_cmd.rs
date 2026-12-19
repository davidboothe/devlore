//! `devlore ac coverage <n>` (issue #15; spec.md): which tests carry each
//! of a spec's AC ids, found with `spec.ac.test_id_pattern` in the files
//! git tracks. An AC without a test is a warning, not an error: the
//! command exits 0 either way.
//!
//! The matching and the table are `devlore_core::coverage`'s; this reads
//! the spec from the forge and the files from the worktree (`git ls-files`,
//! no shell).

use std::path::Path;
use std::process::{Command, Stdio};

use devlore_core::config::Config;
use devlore_core::coverage::{self, AcRow, Hit, IdMatcher};
use devlore_core::spec::read::read;
use devlore_forge::Forge;

use crate::spec_cmd::{fail, forge_err};
use crate::{Failure, Output};

/// The pattern when `spec.ac.test_id_pattern` is unset.
pub const DEFAULT_PATTERN: &str = "\\[#{issue}-AC{n}\\]";

/// Files larger than this aren't searched (generated data, media).
const MAX_FILE: u64 = 4 * 1024 * 1024;

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, Failure> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| fail(format!("could not run git: {e}")))?;
    if !out.status.success() {
        return Err(fail(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// Every hit of `matcher` in the files git tracks under `cwd`'s repository
/// (paths relative to its top), in path and line order.
pub fn search(cwd: &Path, matcher: &IdMatcher) -> Result<Vec<(u64, Hit)>, Failure> {
    let top = String::from_utf8_lossy(&git(cwd, &["rev-parse", "--show-toplevel"])?)
        .trim()
        .to_string();
    let top = Path::new(&top);
    let listed = git(top, &["ls-files", "-z", "--cached"])?;
    let mut hits = Vec::new();
    for raw in listed.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let rel = String::from_utf8_lossy(raw).into_owned();
        let path = top.join(&rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            for (id, matched) in matcher.find(line) {
                hits.push((
                    id,
                    Hit {
                        path: rel.clone(),
                        line: i + 1,
                        text: matched,
                    },
                ));
            }
        }
    }
    Ok(hits)
}

/// `devlore ac coverage <n>`.
pub fn coverage(forge: &dyn Forge, config: &Config, n: u64, cwd: &Path) -> Result<Output, Failure> {
    let issue = forge.issue_get(n).map_err(forge_err)?;
    let spec = read(&issue.body, config)
        .map_err(|e| fail(format!("issue #{n}: {e}")))?
        .spec;
    let acs: Vec<AcRow> = spec
        .acs
        .iter()
        .filter_map(|a| {
            a.id.map(|id| AcRow {
                id,
                level: a.level.clone(),
            })
        })
        .collect();
    if acs.is_empty() {
        return Err(fail(format!("spec #{n} has no acceptance criteria")));
    }
    let pattern = config
        .spec
        .as_ref()
        .and_then(|s| s.ac.as_ref())
        .and_then(|a| a.test_id_pattern.as_deref())
        .filter(|p| !p.is_empty())
        .unwrap_or(DEFAULT_PATTERN);
    let matcher = IdMatcher::new(pattern, n).map_err(|e| fail(e.to_string()))?;
    let hits = search(cwd, &matcher)?;
    let c = coverage::table(&acs, &hits);
    let stderr = if c.missing.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = c.missing.iter().map(|m| format!("AC{m}")).collect();
        format!(
            "warning: no test carries {} (spec.ac.test_id_pattern `{pattern}`)\n",
            list.join(", ")
        )
    };
    Ok(Output {
        stdout: c.table,
        stderr,
        success: true,
    })
}
