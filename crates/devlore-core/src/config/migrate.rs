//! `devlore config migrate` (issue #15; config.md): rewrites a config file
//! written for an older schema `version:` to the current one, one
//! [`Migration`] at a time.
//!
//! Every edit is made to the text in place, never by re-serializing, so
//! comments, key order, quoting and blank lines stay as they were. A
//! migration may only rename keys it declares (and its own `transform`, if
//! any, may move text around); after each step the framework checks that
//! every other key is still there with the same value, and refuses the
//! result otherwise. So a migration can never drop or weaken a shared key,
//! a merge rule or any other policy setting by accident.
//!
//! There is only schema version 1 so far, so [`MIGRATIONS`] is empty; the
//! framework's tests use a test-only version 0.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::render::compact_json;
use super::tree::{self, Layer, Node, Source, SourceKind, Value};

/// A migration's own edit of a file's text.
pub type Transform = fn(&str) -> Result<String, String>;

/// One step from schema version `from` to `to`.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub from: i64,
    pub to: i64,
    /// Keys renamed in place: the dotted path of the key as `from` writes
    /// it, and its new name (same parent), e.g.
    /// `("agents.*.cmd", "command")`. A `*` segment matches every key of a
    /// map.
    pub renames: &'static [(&'static str, &'static str)],
    /// What a person reads in `config migrate`'s output.
    pub note: &'static str,
    /// An extra edit of the text, after the renames. Its result must still
    /// pass the framework's check.
    pub transform: Option<Transform>,
}

/// The migrations this binary knows, oldest first. Empty while schema
/// version 1 is the only one.
pub const MIGRATIONS: &[Migration] = &[];

/// What [`migrate`] did to one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Migrated {
    /// The file names no `version:` (it reads as the current one), or the
    /// current one already.
    Current,
    /// The new text, and the notes of the steps it took.
    Rewritten {
        from: i64,
        to: i64,
        text: String,
        notes: Vec<String>,
    },
}

fn parse(text: &str, path: &str) -> Result<Node, String> {
    tree::parse(&Arc::new(Source {
        layer: Layer::Project,
        kind: SourceKind::File { path: path.into() },
        text: text.into(),
    }))
    .map_err(|d| format!("{path}: {}", d.message))
}

/// Rewrites `text` (the file at `path`) from its `version:` to `current`
/// through `migrations`. Refuses a version newer than `current`, a version
/// with no migration path, and any step whose result changes or drops a key
/// it didn't declare as renamed.
pub fn migrate(
    text: &str,
    path: &str,
    migrations: &[Migration],
    current: i64,
) -> Result<Migrated, String> {
    let root = parse(text, path)?;
    let Some(version_node) = root.get("version") else {
        return Ok(Migrated::Current);
    };
    let Value::Int(start) = version_node.value else {
        return Err(format!(
            "{path}:{}: `version` is not a number",
            version_node.origin.line
        ));
    };
    if start == current {
        return Ok(Migrated::Current);
    }
    if start > current {
        return Err(format!(
            "{path} is schema version {start}, newer than this devlore's {current}: update \
             devlore (`devlore self update`)"
        ));
    }
    let mut version = start;
    let mut text = text.to_string();
    let mut notes = Vec::new();
    while version < current {
        let step = migrations
            .iter()
            .find(|m| m.from == version && m.to > version && m.to <= current)
            .ok_or_else(|| {
                format!("{path}: devlore has no migration from schema version {version}")
            })?;
        text = apply(&text, path, step)?;
        notes.push(format!("{} → {}: {}", step.from, step.to, step.note));
        version = step.to;
    }
    Ok(Migrated::Rewritten {
        from: start,
        to: current,
        text,
        notes,
    })
}

/// One step: renames, the transform, the check, then the new `version:`.
fn apply(text: &str, path: &str, step: &Migration) -> Result<String, String> {
    let before = parse(text, path)?;
    let mut edits: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut moved: Vec<(String, String)> = Vec::new();
    for (pattern, new_name) in step.renames {
        let parts: Vec<&str> = pattern.split('.').collect();
        rename_edits(&before, &parts, "", new_name, &mut edits, &mut moved);
    }
    let mut out = edit(text, edits)?;
    if let Some(transform) = step.transform {
        out = transform(&out)?;
    }
    // The check: every leaf as it was, renamed where declared, and
    // nothing else gone or changed (`version` aside).
    let after = parse(&out, path)?;
    let mut expected = leaves(&before);
    for (old, new) in &moved {
        let keys: Vec<String> = expected
            .keys()
            .filter(|k| *k == old || k.starts_with(&format!("{old}.")))
            .cloned()
            .collect();
        for k in keys {
            let v = expected.remove(&k).expect("listed above");
            expected.insert(format!("{new}{}", &k[old.len()..]), v);
        }
    }
    let actual = leaves(&after);
    let mut problems = Vec::new();
    for (k, v) in &expected {
        match actual.get(k) {
            None => problems.push(format!("drops `{k}`")),
            Some(a) if a != v => problems.push(format!("changes `{k}` from {v} to {a}")),
            _ => {}
        }
    }
    for k in actual.keys().filter(|k| !expected.contains_key(*k)) {
        problems.push(format!("adds `{k}`"));
    }
    if !problems.is_empty() {
        return Err(format!(
            "{path}: the migration from version {} to {} was refused, nothing was written: it {}",
            step.from,
            step.to,
            problems.join(", ")
        ));
    }
    // The version, last, in place.
    let node = after
        .get("version")
        .ok_or_else(|| format!("{path}: the migration removed `version`"))?;
    let o = &node.origin;
    edit(&out, vec![(o.line, o.col, o.width, step.to.to_string())])
}

/// Every leaf of a file, by dotted key (list items by index), with its
/// value as compact JSON; `version` left out.
fn leaves(root: &Node) -> BTreeMap<String, String> {
    fn walk(path: String, node: &Node, out: &mut BTreeMap<String, String>) {
        match &node.value {
            Value::Map(entries) if !entries.is_empty() => {
                for e in entries {
                    let p = if path.is_empty() {
                        e.key.clone()
                    } else {
                        format!("{path}.{}", e.key)
                    };
                    walk(p, &e.node, out);
                }
            }
            _ => {
                out.insert(path, compact_json(node));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(String::new(), root, &mut out);
    out.remove("version");
    out
}

/// The edits that rename every key matching `parts` (from `node`, at
/// `path`) to `new_name`, and the (old, new) dotted keys they move.
fn rename_edits(
    node: &Node,
    parts: &[&str],
    path: &str,
    new_name: &str,
    edits: &mut Vec<(usize, usize, usize, String)>,
    moved: &mut Vec<(String, String)>,
) {
    let Value::Map(entries) = &node.value else {
        return;
    };
    let Some((first, rest)) = parts.split_first() else {
        return;
    };
    for e in entries.iter().filter(|e| *first == "*" || e.key == *first) {
        let here = if path.is_empty() {
            e.key.clone()
        } else {
            format!("{path}.{}", e.key)
        };
        if rest.is_empty() {
            if e.key == new_name {
                continue;
            }
            let o = &e.key_origin;
            edits.push((o.line, o.col, o.width, new_name.to_string()));
            let new = match here.rsplit_once('.') {
                Some((parent, _)) => format!("{parent}.{new_name}"),
                None => new_name.to_string(),
            };
            moved.push((here, new));
        } else {
            rename_edits(&e.node, rest, &here, new_name, edits, moved);
        }
    }
}

/// Replaces spans of `text` (1-based line, 1-based column in characters,
/// width in characters), each with its new text.
fn edit(text: &str, mut edits: Vec<(usize, usize, usize, String)>) -> Result<String, String> {
    // Last first, so earlier positions stay valid.
    edits.sort_by_key(|e| std::cmp::Reverse((e.0, e.1)));
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    for (line, col, width, new) in edits {
        let l = lines
            .get_mut(line.wrapping_sub(1))
            .ok_or_else(|| format!("internal error: no line {line}"))?;
        let chars: Vec<char> = l.chars().collect();
        let start = col.saturating_sub(1);
        if start + width > chars.len() {
            return Err(format!("internal error: no column {col} on line {line}"));
        }
        let mut s: String = chars[..start].iter().collect();
        s.push_str(&new);
        s.extend(&chars[start + width..]);
        *l = s;
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RENAME_CMD: Migration = Migration {
        from: 0,
        to: 1,
        renames: &[("agents.*.cmd", "command")],
        note: "agents.<id>.cmd is now agents.<id>.command",
        transform: None,
    };

    fn drop_merge(text: &str) -> Result<String, String> {
        Ok(text
            .lines()
            .filter(|l| !l.contains("merger"))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[test]
    fn a_file_at_the_current_version_or_without_one_is_left_alone() {
        assert_eq!(
            migrate("version: 1\n", "c", &[RENAME_CMD], 1).unwrap(),
            Migrated::Current
        );
        assert_eq!(
            migrate("project: { name: x }\n", "c", &[RENAME_CMD], 1).unwrap(),
            Migrated::Current
        );
        assert!(migrate("version: 2\n", "c", &[RENAME_CMD], 1).is_err());
        assert!(migrate("version: 0\n", "c", &[], 1).is_err());
    }

    #[test]
    fn a_migration_that_drops_or_weakens_a_key_is_refused() {
        let weaken = Migration {
            transform: Some(drop_merge),
            ..RENAME_CMD
        };
        let text = "version: 0\nmerge:\n  rules:\n    - { target: main, merger: human }\n";
        let err = migrate(text, ".devlore/config.yaml", &[weaken], 1).unwrap_err();
        assert!(err.contains("was refused"), "{err}");
        assert!(err.contains("merge.rules"), "{err}");

        fn loosen(text: &str) -> Result<String, String> {
            Ok(text.replace("merger: human", "merger: agent"))
        }
        let loosen = Migration {
            transform: Some(loosen),
            ..RENAME_CMD
        };
        let err = migrate(text, "c", &[loosen], 1).unwrap_err();
        assert!(err.contains("changes `merge.rules`"), "{err}");
    }
}
